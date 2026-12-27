use reqwest::{
    dns::{Addrs, Name, Resolve, Resolving},
    redirect::Policy,
    Client, ClientBuilder, Response, Url,
};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    os::windows::{fs::OpenOptionsExt, io::OwnedHandle},
    path::Path,
    ptr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tauri::{ipc::Channel, Manager, WebviewWindow};
use tempfile::TempPath;
use tokio::{io::AsyncWriteExt, sync::oneshot};
use wayrill_ipc::windows::request;
use windows_sys::Win32::{
    NetworkManagement::{
        Dns::{
            DnsFree, DnsFreeRecordList, DnsQueryEx, DNS_QUERY_BYPASS_CACHE,
            DNS_QUERY_NO_HOSTS_FILE, DNS_QUERY_NO_MULTICAST, DNS_QUERY_REQUEST,
            DNS_QUERY_REQUEST_VERSION1, DNS_QUERY_RESULT, DNS_TYPE_A, DNS_TYPE_AAAA,
        },
        IpHelper::{
            ConvertInterfaceAliasToLuid, GetBestRoute2, GetIpInterfaceEntry, MIB_IPFORWARD_ROW2,
            MIB_IPINTERFACE_ROW,
        },
        Ndis::NET_LUID_LH,
    },
    Networking::WinSock::{AF_INET, AF_INET6, SOCKADDR_INET},
    Storage::FileSystem::FILE_SHARE_READ,
    UI::WindowsAndMessaging::SW_SHOWNORMAL,
};

use crate::{routing_source::proxy_port, shell::RELEASES};

const RELEASE_API: &str = "https://api.github.com/repos/eliotcougar/Wayrill/releases";
const MAX_METADATA: usize = 2 * 1024 * 1024;
const MAX_INSTALLER: u64 = 512 * 1024 * 1024;
const CANCELLED: &str = "Update download cancelled.";

enum UpdateState {
    Idle,
    Downloading(Option<oneshot::Sender<()>>),
    Installing,
}

static UPDATE: Mutex<UpdateState> = Mutex::new(UpdateState::Idle);

struct UpdateJob;

impl Drop for UpdateJob {
    fn drop(&mut self) {
        *UPDATE.lock().unwrap() = UpdateState::Idle;
    }
}

#[derive(Clone, Serialize)]
#[serde(tag = "phase", rename_all = "camelCase")]
pub enum Progress {
    Preparing,
    Downloading { received: u64, total: u64 },
    Verifying,
    Installing,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    state: String,
    size: u64,
    digest: Option<String>,
    browser_download_url: String,
}

struct Installer {
    url: String,
    size: u64,
    sha256: [u8; 32],
}

#[tauri::command]
pub async fn install_update(
    window: WebviewWindow,
    tag: String,
    direct: bool,
    progress: Channel<Progress>,
) -> Result<(), String> {
    if window.label() != "main" {
        return Err("Start updates from the main Wayrill window.".into());
    }
    let version = newer_version(&tag, env!("CARGO_PKG_VERSION"))?;
    let (cancel, mut cancelled) = oneshot::channel();
    let _job = {
        let mut state = UPDATE.lock().unwrap();
        if !matches!(*state, UpdateState::Idle) {
            return Err("An update is already in progress.".into());
        }
        *state = UpdateState::Downloading(Some(cancel));
        UpdateJob
    };
    progress
        .send(Progress::Preparing)
        .map_err(|_| "The update window is no longer available.")?;
    let folder = window
        .app_handle()
        .path()
        .app_local_data_dir()
        .map_err(|e| e.to_string())?
        .join("Updates");
    let (path, installer) = tokio::select! {
        biased;
        _ = &mut cancelled => return Err(CANCELLED.into()),
        result = stage_update(&folder, &tag, &version, direct, &progress) => result?,
    };
    {
        let mut state = UPDATE.lock().unwrap();
        if cancelled.try_recv().is_ok() {
            return Err(CANCELLED.into());
        }
        *state = UpdateState::Installing;
    }
    progress
        .send(Progress::Verifying)
        .map_err(|_| "The update window is no longer available.")?;
    let (path, verified) = tauri::async_runtime::spawn_blocking(move || {
        // Deny write and delete sharing from the start of verification through launch.
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)
            .map_err(file_error)?;
        verify(&file, &installer)?;
        Ok::<_, String>((path, file))
    })
    .await
    .map_err(|_| "Could not verify the installer.")??;
    progress
        .send(Progress::Installing)
        .map_err(|_| "The update window is no longer available.")?;
    let (started, process) = oneshot::channel();
    window
        .clone()
        .run_on_main_thread(move || {
            let result = window
                .hwnd()
                .map_err(|_| "Could not find the Wayrill window.".into())
                .and_then(|hwnd| {
                    crate::elevated_process::launch(hwnd.0, &path, "--unattended", SW_SHOWNORMAL)
                });
            drop(verified);
            let _ = started.send(result.map(|process| (process, path)));
        })
        .map_err(|_| "Could not start the Wayrill installer.")?;
    let (process, path) = process
        .await
        .map_err(|_| "Could not start the Wayrill installer.")??;
    tauri::async_runtime::spawn_blocking(move || {
        let result = wait_for_installer(process);
        drop(path);
        result
    })
    .await
    .map_err(|_| "Could not check the result of the installer.")?
}

#[tauri::command]
pub fn cancel_update_download(window: WebviewWindow) {
    if window.label() != "main" {
        return;
    }
    let mut state = UPDATE.lock().unwrap();
    if let UpdateState::Downloading(cancel) = &mut *state {
        // Keep the slot occupied until install_update has unwound.
        if let Some(cancel) = cancel.take() {
            let _ = cancel.send(());
        }
    }
}

fn newer_version(tag: &str, installed: &str) -> Result<Version, String> {
    let version = Version::parse(tag.strip_prefix('v').unwrap_or(tag))
        .ok()
        .filter(|_| tag.len() <= 128)
        .ok_or("Invalid Wayrill release tag.")?;
    let installed = Version::parse(installed).map_err(|_| "Invalid installed version.")?;
    if !version.cmp_precedence(&installed).is_gt() {
        return Err("This release is no newer than the installed version.".into());
    }
    Ok(version)
}

fn release_installer(release: Release, tag: &str, version: &Version) -> Result<Installer, String> {
    if release.draft || release.tag_name != tag {
        return Err("GitHub returned a different release.".into());
    }
    let name = format!("Wayrill_{version}_x64-setup.exe");
    let url = format!("{RELEASES}/download/{tag}/{name}");
    let mut assets = release
        .assets
        .into_iter()
        .filter(|asset| asset.name == name);
    let asset = assets
        .next()
        .filter(|asset| {
            asset.state == "uploaded"
                && (1..=MAX_INSTALLER).contains(&asset.size)
                && asset.browser_download_url == url
                && assets.next().is_none()
        })
        .ok_or("The release has no supported Windows installer.")?;
    let digest = asset
        .digest
        .as_deref()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .ok_or("GitHub has not published a checksum for this installer.")?;
    let mut sha256 = [0; 32];
    hex::decode_to_slice(digest, &mut sha256)
        .map_err(|_| "GitHub has not published a valid checksum for this installer.")?;
    Ok(Installer {
        url,
        size: asset.size,
        sha256,
    })
}

#[derive(Deserialize, Serialize)]
pub struct ReleaseSummary {
    tag_name: String,
    draft: bool,
    prerelease: bool,
}

#[tauri::command]
pub async fn list_update_releases(
    window: WebviewWindow,
    direct: bool,
) -> Result<Vec<ReleaseSummary>, String> {
    if window.label() != "main" {
        return Err("Check for updates from the main Wayrill window.".into());
    }
    tokio::time::timeout(Duration::from_secs(15), async {
        let client = download_client(direct).await?;
        let mut releases = Vec::new();
        for page in 1..=100 {
            // Use the Link header only as a continuation flag. Never follow a supplied URL.
            let response = get(&client, &format!("{RELEASE_API}?per_page=30&page={page}")).await?;
            let more = response
                .headers()
                .get(reqwest::header::LINK)
                .and_then(|link| link.to_str().ok())
                .is_some_and(|link| link.contains("rel=\"next\""));
            releases.extend(metadata::<Vec<ReleaseSummary>>(response).await?);
            if !more {
                return Ok(releases);
            }
        }
        Err("GitHub returned too many release pages.".into())
    })
    .await
    .map_err(|_| "The update check timed out.")?
}

async fn metadata<T: serde::de::DeserializeOwned>(mut response: Response) -> Result<T, String> {
    let mut metadata = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network_error)? {
        if metadata.len() + chunk.len() > MAX_METADATA {
            return Err("GitHub release metadata exceeded the allowed size.".into());
        }
        metadata.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&metadata)
        .map_err(|_| "GitHub returned invalid release metadata.".into())
}

async fn stage_update(
    folder: &Path,
    tag: &str,
    version: &Version,
    direct: bool,
    progress: &Channel<Progress>,
) -> Result<(TempPath, Installer), String> {
    let client = download_client(direct).await?;
    let response = get(&client, &format!("{RELEASE_API}/tags/{tag}")).await?;
    let installer = release_installer(metadata(response).await?, tag, version)?;
    let mut response = get(&client, &installer.url).await?;
    if response
        .content_length()
        .is_some_and(|size| size != installer.size)
    {
        return Err("The installer size does not match the GitHub release.".into());
    }
    tokio::fs::create_dir_all(folder)
        .await
        .map_err(file_error)?;
    remove_stale_installers(folder);
    let (file, path) = tempfile::Builder::new()
        .prefix("installer-")
        .suffix(".exe")
        .tempfile_in(folder)
        .map_err(file_error)?
        .into_parts();
    let mut file = tokio::fs::File::from_std(file);
    let total = installer.size;
    let mut received = 0;
    let mut last_report = 0;
    let _ = progress.send(Progress::Downloading { received, total });
    while let Some(chunk) = response.chunk().await.map_err(network_error)? {
        received += chunk.len() as u64;
        if received > total {
            return Err("The installer size does not match the GitHub release.".into());
        }
        file.write_all(&chunk).await.map_err(file_error)?;
        if received == total || received - last_report >= (total / 100).max(1) {
            progress
                .send(Progress::Downloading { received, total })
                .map_err(|_| "The update window is no longer available.")?;
            last_report = received;
        }
    }
    if received != total {
        return Err("The installer download was incomplete.".into());
    }
    file.flush().await.map_err(file_error)?;
    Ok((path, installer))
}

fn verify(file: impl Read, installer: &Installer) -> Result<(), String> {
    let mut file = file.take(installer.size + 1);
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).map_err(file_error)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    if file.limit() != 1 || hash.finalize().as_slice() != installer.sha256 {
        return Err("Installer verification failed. No update was installed.".into());
    }
    Ok(())
}

async fn get(client: &Client, url: &str) -> Result<Response, String> {
    let response = client.get(url).send().await.map_err(network_error)?;
    if !response.status().is_success() {
        return Err(format!(
            "GitHub returned HTTP {}.",
            response.status().as_u16()
        ));
    }
    Ok(response)
}

fn permitted_redirect(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(
            url.host_str(),
            Some(
                "github.com"
                    | "release-assets.githubusercontent.com"
                    | "objects.githubusercontent.com"
            )
        )
}

async fn download_client(direct: bool) -> Result<Client, String> {
    let mut builder = Client::builder()
        .no_proxy()
        .https_only(true)
        .user_agent(concat!("Wayrill/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(60))
        .redirect(Policy::custom(|redirect| {
            if redirect.previous().len() < 5 && permitted_redirect(redirect.url()) {
                redirect.follow()
            } else {
                redirect.error("Unexpected installer download redirect.")
            }
        }));
    let status = match request("service.status", json!({})).await {
        Ok(status) => status,
        // Direct downloads must also work when the networking service needs repair.
        Err(error) if direct && error.code == "SERVICE_UNAVAILABLE" => {
            return builder.build().map_err(network_error);
        }
        Err(error) => {
            return Err(format!(
                "Could not determine the current download route. {}",
                error.message
            ));
        }
    };
    let tun = &status["tun"];
    let host_tun_index = tun["interfaceIndex"]
        .as_u64()
        .and_then(|i| u32::try_from(i).ok());
    if direct {
        if host_tun_index.is_some() {
            let uplink = tun["uplink"]
                .as_str()
                .ok_or("The active TUN adapter has no direct uplink.")?;
            let name: Vec<u16> = uplink.encode_utf16().chain(Some(0)).collect();
            let mut luid = NET_LUID_LH::default();
            // Windows reads the terminated alias and writes the corresponding interface LUID.
            // SAFETY: The alias is terminated and luid is a writable output.
            if unsafe { ConvertInterfaceAliasToLuid(name.as_ptr(), &mut luid) } != 0 {
                return Err("Could not find the active TUN uplink.".into());
            }
            builder = bind_download(builder, luid, 0, true)?;
        }
    } else {
        let applied = request("config.get", json!({}))
            .await
            .map_err(|e| e.message)?;
        if let Some(port) = proxy_port(&applied, &status) {
            builder = builder.proxy(
                reqwest::Proxy::https(format!("http://127.0.0.1:{port}")).map_err(network_error)?,
            );
        } else if let Some(index) = host_tun_index.filter(|_| tun["state"] == "running") {
            builder = bind_download(builder, NET_LUID_LH::default(), index, false)?;
        } else {
            return Err(
                "Start Wayrill with TUN or a local HTTP-compatible proxy, or select Download updates directly."
                    .into(),
            );
        }
    }
    builder.build().map_err(network_error)
}

fn bind_download(
    builder: ClientBuilder,
    luid: NET_LUID_LH,
    index: u32,
    direct: bool,
) -> Result<ClientBuilder, String> {
    let (address, route_index) = [AF_INET, AF_INET6]
        .into_iter()
        .find_map(|family| route_source(luid, index, family))
        .ok_or(if direct {
            "The TUN uplink has no usable direct route for the update."
        } else {
            "The active TUN adapter has no usable route for the update."
        })?;
    let builder = builder.local_address(address);
    if direct {
        // Bypass synthetic responses cached by Windows while FakeDNS is active.
        return Ok(builder.dns_resolver(Arc::new(UplinkDns {
            index: route_index,
            ipv4: address.is_ipv4(),
        })));
    }
    Ok(builder)
}

fn route_source(luid: NET_LUID_LH, index: u32, family: u16) -> Option<(IpAddr, u32)> {
    let mut row = MIB_IPINTERFACE_ROW {
        Family: family,
        InterfaceLuid: luid,
        InterfaceIndex: index,
        ..Default::default()
    };
    // Strong-host sends keep sockets bound to this address on its owning interface.
    // SAFETY: The initialized family and interface identify the row, which Windows may update in
    // place.
    if unsafe { GetIpInterfaceEntry(&mut row) } != 0 || row.WeakHostSend != 0 {
        return None;
    }
    let mut destination = SOCKADDR_INET::default();
    if family == AF_INET {
        destination.Ipv4.sin_family = AF_INET;
        destination.Ipv4.sin_addr.S_un.S_addr = u32::from_ne_bytes([1, 1, 1, 1]);
    } else {
        destination.Ipv6.sin6_family = AF_INET6;
        destination.Ipv6.sin6_addr.u.Byte =
            Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111).octets();
    }
    let mut route = MIB_IPFORWARD_ROW2::default();
    let mut source = SOCKADDR_INET::default();
    // This queries Windows' routing table for a source on the specified interface.
    // It does not contact the address used for the lookup.
    // SAFETY: The destination is initialized for its family. The input LUID and disjoint output
    // rows live through the query.
    let code = unsafe {
        GetBestRoute2(
            &row.InterfaceLuid,
            0,
            ptr::null(),
            &destination,
            0,
            &mut route,
            &mut source,
        )
    };
    if code != 0 || route.InterfaceIndex != row.InterfaceIndex {
        return None;
    }
    // SAFETY: GetBestRoute2 initialized source. Its family selects the active address fields.
    let address: IpAddr = unsafe {
        match source.si_family {
            AF_INET => Ipv4Addr::from(source.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes()).into(),
            AF_INET6 => Ipv6Addr::from(source.Ipv6.sin6_addr.u.Byte).into(),
            _ => return None,
        }
    };
    (!address.is_unspecified()).then_some((address, row.InterfaceIndex))
}

struct UplinkDns {
    index: u32,
    ipv4: bool,
}

impl Resolve for UplinkDns {
    fn resolve(&self, name: Name) -> Resolving {
        let index = self.index;
        let query_type = if self.ipv4 { DNS_TYPE_A } else { DNS_TYPE_AAAA };
        Box::pin(async move {
            let addresses = tokio::task::spawn_blocking(move || {
                resolve_on_uplink(name.as_str(), index, query_type)
            })
            .await??;
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

fn resolve_on_uplink(host: &str, index: u32, query_type: u16) -> io::Result<Vec<SocketAddr>> {
    let name: Vec<u16> = host.encode_utf16().chain([b'.' as u16, 0]).collect();
    let request = DNS_QUERY_REQUEST {
        Version: DNS_QUERY_REQUEST_VERSION1,
        QueryName: name.as_ptr(),
        QueryType: query_type,
        QueryOptions: (DNS_QUERY_BYPASS_CACHE | DNS_QUERY_NO_HOSTS_FILE | DNS_QUERY_NO_MULTICAST)
            .into(),
        InterfaceIndex: index,
        ..Default::default()
    };
    let mut result = DNS_QUERY_RESULT {
        Version: DNS_QUERY_REQUEST_VERSION1,
        ..Default::default()
    };
    // SAFETY: No callback is set, so the terminated name and versioned request and result
    // structures stay live through completion.
    let code = unsafe { DnsQueryEx(&request, &mut result, ptr::null_mut()) };
    let mut addresses = Vec::new();
    let mut record = result.pQueryRecords;
    // DNS records have variable-sized data. Read only fields for the requested type.
    while !record.is_null() {
        // SAFETY: DNS owns this list until DnsFree. Only access the header and the
        // matching payload, never form a reference to a full variable-length record.
        let (next, address) = unsafe {
            let kind = (*record).wType;
            let address: Option<IpAddr> = match kind {
                DNS_TYPE_A if kind == query_type && (*record).wDataLength >= 4 => {
                    Some(Ipv4Addr::from((*record).Data.A.IpAddress.to_ne_bytes()).into())
                }
                DNS_TYPE_AAAA if kind == query_type && (*record).wDataLength >= 16 => {
                    Some(Ipv6Addr::from((*record).Data.AAAA.Ip6Address.IP6Byte).into())
                }
                _ => None,
            };
            ((*record).pNext, address)
        };
        if let Some(address) = address {
            addresses.push(SocketAddr::new(address, 0));
        }
        record = next;
    }
    if !result.pQueryRecords.is_null() {
        // SAFETY: The original list head came from DnsQueryEx and no borrowed records remain.
        unsafe { DnsFree(result.pQueryRecords.cast(), DnsFreeRecordList) };
    }
    let status = if code == 0 { result.QueryStatus } else { code };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status));
    }
    if addresses.is_empty() {
        return Err(io::Error::other(
            "The direct uplink DNS returned no usable addresses.",
        ));
    }
    Ok(addresses)
}

fn wait_for_installer(process: OwnedHandle) -> Result<(), String> {
    let code = crate::elevated_process::wait_for_exit(process)
        .map_err(|_| "Could not check the result of the installer.")?;
    if code != 0 {
        return Err(format!(
            "The installer stopped without completing (exit {code})."
        ));
    }
    Ok(())
}

fn remove_stale_installers(folder: &Path) {
    // A successful self-update exits this process before TempPath can clean up.
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with("installer-")
            && name.ends_with(".exe")
            && entry.file_type().is_ok_and(|kind| kind.is_file())
            && entry
                .metadata()
                .and_then(|info| info.modified())
                .is_ok_and(|time| {
                    time.elapsed()
                        .is_ok_and(|age| age >= Duration::from_secs(3600))
                })
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn network_error(error: reqwest::Error) -> String {
    format!("Update download failed. {}", error.without_url())
}

fn file_error(error: io::Error) -> String {
    format!("Could not access the update file. {error}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_the_expected_release_and_exact_installer_bytes() {
        let tag = "v0.40.0";
        let version = newer_version(tag, "0.39.12").unwrap();
        let payload = b"installer bytes";
        let release = json!({
            "tag_name": tag,
            "draft": false,
            "assets": [{
                "name": "Wayrill_0.40.0_x64-setup.exe",
                "state": "uploaded",
                "size": payload.len(),
                "digest": format!("sha256:{}", hex::encode(Sha256::digest(payload))),
                "browser_download_url": format!("{RELEASES}/download/{tag}/Wayrill_0.40.0_x64-setup.exe")
            }]
        });
        let installer = release_installer(
            serde_json::from_value(release.clone()).unwrap(),
            tag,
            &version,
        )
        .unwrap();
        assert!(verify(&payload[..], &installer).is_ok());
        assert!(verify(&b"installer BYTEs"[..], &installer).is_err());
        assert!(verify(&b"installer bytes trailing data"[..], &installer).is_err());
        assert!(verify(&b"installer"[..], &installer).is_err());

        for (field, value) in [
            ("digest", json!(null)),
            ("digest", json!("sha256:xx")),
            (
                "browser_download_url",
                json!("https://example.com/installer.exe"),
            ),
        ] {
            let mut invalid = release.clone();
            invalid["assets"][0][field] = value;
            assert!(
                release_installer(serde_json::from_value(invalid).unwrap(), tag, &version).is_err()
            );
        }
        assert!(newer_version(tag, "0.40.0").is_err());
        assert!(newer_version(tag, "0.40.1").is_err());
        assert!(newer_version("../v0.40.0", "0.39.12").is_err());
    }
}
