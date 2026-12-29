//! Browser native messaging host. No arbitrary service calls, shell, or HTTP listener.
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{self, Read, Write};
use wayrill_protocol::{
    companion::{normalize_host, Lookup},
    ApiError, Result,
};
mod browser_timezone;
mod desktop;
mod integrity;

const MAX_INPUT: u32 = 64 * 1024;
const MAX_OUTPUT: u32 = 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: u32,
    id: u32,
    method: String,
    params: Value,
}
fn decode(bytes: &[u8]) -> std::result::Result<Request, (u32, ApiError)> {
    let request: Request = serde_json::from_slice(bytes).map_err(|_| {
        (
            0,
            ApiError::new("INVALID_REQUEST", "Invalid Companion request."),
        )
    })?;
    // The browser discards replies for any other request, including errors.
    let id = request.id;
    validate(request).map_err(|error| (id, error))
}

fn validate(mut request: Request) -> Result<Request> {
    if request.version != 1
        || ![
            "routes",
            "editDomain",
            "timezone",
            "timezoneChoices",
            "timezoneGet",
            "timezoneSet",
            "timezoneNotify",
        ]
        .contains(&request.method.as_str())
    {
        return Err(ApiError::new(
            "UNSUPPORTED",
            "Only Companion v1 routes, domain edits and timezone lookups are supported.",
        ));
    }
    if request.method == "routes" {
        if !request.params.is_object() || request.params.get("browser").is_some() {
            return Err(ApiError::new(
                "INVALID_REQUEST",
                "Browser identity is native only.",
            ));
        }
        let lookup: Lookup = serde_json::from_value(request.params)
            .map_err(|_| ApiError::new("INVALID_REQUEST", "Invalid routes request."))?;
        // webRequest includes failed URLs. Keep each accepted host with its
        // own ports and time window, even when an earlier host was skipped.
        let (hosts, windows): (Vec<_>, Vec<_>) = lookup
            .observations()?
            .filter_map(|(host, window)| normalize_host(&host).ok().map(|host| (host, window)))
            .unzip();
        request.params = json!({"hosts": hosts, "windows": windows});
    } else if request.method == "timezone" {
        let input: wayrill_protocol::companion::TimezoneRequest =
            wayrill_protocol::params(request.params.clone())?;
        if let Some(selection) = input.selection {
            selection.validate()?;
        }
    } else if request.method == "timezoneSet" {
        let input: browser_timezone::Set = wayrill_protocol::params(request.params.clone())?;
        input.validate()?;
    } else if ["timezoneGet", "timezoneNotify"].contains(&request.method.as_str()) {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Empty {}
        let _: Empty = wayrill_protocol::params(request.params.clone())?;
    } else if request.method == "timezoneChoices" {
        let input: wayrill_protocol::companion::TimezoneChoices =
            wayrill_protocol::params(request.params.clone())?;
        input.validate()?;
    } else {
        let edit: wayrill_protocol::companion::RuleRequest = serde_json::from_value(request.params)
            .map_err(|_| ApiError::new("INVALID_REQUEST", "Invalid domain edit request."))?;
        request.params = json!(edit.normalized()?);
    }
    Ok(request)
}
async fn timezone(params: Value) -> Result<Value> {
    let selected_version = params["selection"]["version"].as_u64();
    let started = wayrill_ipc::windows::request("companion.timezoneStart", params).await?;
    let job = started["job"]
        .as_u64()
        .ok_or_else(|| ApiError::new("TIMEZONE_UNAVAILABLE", "No Main outbound probe."))?;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let current =
            wayrill_ipc::windows::request("outbounds.testGet", json!({"job":job})).await?;
        if current["busy"] == false {
            let result = &current["results"][0];
            if let (Some(zone), Some(ip)) = (result["timezone"].as_str(), result["ip"].as_str()) {
                let applied = wayrill_ipc::windows::request("config.get", json!({})).await?;
                let changed_stash = if let Some(version) = selected_version {
                    wayrill_ipc::windows::request("subscriptions.status", json!({})).await?
                        ["version"]
                        .as_u64()
                        != Some(version)
                } else {
                    false
                };
                if applied["revision"] != started["revision"] || changed_stash {
                    return Err(ApiError::new(
                        "CONFIG_CHANGED",
                        "Outbound settings changed during lookup. Try again.",
                    ));
                }
                return Ok(
                    json!({"timezone":zone,"ip":ip,"name":result.get("name").unwrap_or(&started["name"]),"revision":started["revision"]}),
                );
            }
            return Err(ApiError::new(
                "TIMEZONE_UNAVAILABLE",
                "Cannot determine the selected outbound's exit timezone.",
            ));
        }
        if tokio::time::Instant::now() >= deadline {
            let _ = wayrill_ipc::windows::request("outbounds.testCancel", json!({"job":job})).await;
            return Err(ApiError::new(
                "TIMEOUT",
                "Main outbound timezone lookup timed out.",
            ));
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
}
fn edit_domain(params: &Value, firefox: bool) -> Result<Value> {
    let desktop = integrity::desktop().map_err(|_| {
        ApiError::new(
            "DESKTOP_UNAVAILABLE",
            "Install Wayrill to use its rule editor.",
        )
    })?;
    desktop::launch(
        &desktop,
        &["--companion-domain", &params.to_string()],
        firefox,
    )
    .map_err(|_| ApiError::new("DESKTOP_UNAVAILABLE", "Cannot open Wayrill's rule editor."))?;
    Ok(json!({"opened":true}))
}
fn read_frame(reader: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut header = [0; 4];
    // EOF between messages is normal; a partial length is a protocol error.
    if reader.read(&mut header[..1])? == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut header[1..])?;
    let length = u32::from_le_bytes(header);
    if length == 0 || length > MAX_INPUT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid Companion frame size.",
        ));
    }
    let mut bytes = vec![0; length as usize];
    reader.read_exact(&mut bytes)?;
    Ok(Some(bytes))
}
fn write_frame(writer: &mut impl Write, value: &Value) -> io::Result<()> {
    let bytes = serde_json::to_vec(value)?;
    let length = u32::try_from(bytes.len())
        .ok()
        .filter(|&length| length <= MAX_OUTPUT)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "Companion response exceeds 1 MiB.",
            )
        })?;
    writer.write_all(&length.to_le_bytes())?;
    writer.write_all(&bytes)?;
    writer.flush()
}
#[tokio::main(flavor = "current_thread")]
async fn main() {
    // Browsers enforce the manifest's exact extension allowlist. The service
    // independently authenticates this normal-user process via its existing pipe.
    // stdout belongs exclusively to binary-framed messages, including on failure.
    if let Err(error) = run().await {
        eprintln!("Wayrill Companion: {error}");
    }
}
async fn run() -> io::Result<()> {
    // Compiled package identity, not a service-supplied reload command. An old
    // bridge remains compatible; upgraded files can reload their unpacked copy.
    let extension: Value =
        serde_json::from_str(include_str!("../../../extensions/companion/manifest.json"))?;
    let gecko: Value =
        serde_json::from_str(include_str!("../../../extensions/companion/firefox.json"))?;
    let firefox_release: Value =
        serde_json::from_str(include_str!("../../../extensions/signed/firefox.json"))?;
    // Firefox passes the host manifest path, then the add-on ID. This selects
    // its job-lifetime behavior, not authorization or a caller-supplied command.
    let firefox = std::env::args()
        .nth(2)
        .is_some_and(|id| gecko["gecko"]["id"] == id);
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let caller = std::cell::OnceCell::new();
    while let Some(bytes) = read_frame(&mut input)? {
        let (id, result) = match decode(&bytes) {
            Ok(request) => {
                let result = if request.method == "editDomain" {
                    edit_domain(&request.params, firefox)
                } else if request.method == "timezone" {
                    tokio::time::timeout(
                        std::time::Duration::from_secs(35),
                        timezone(request.params),
                    )
                    .await
                    .unwrap_or_else(|_| {
                        Err(ApiError::new(
                            "TIMEOUT",
                            "Main outbound timezone lookup timed out.",
                        ))
                    })
                } else if ["timezoneGet", "timezoneSet", "timezoneNotify"]
                    .contains(&request.method.as_str())
                {
                    browser_timezone::request(&request.method, request.params).await
                } else if request.method == "timezoneChoices" {
                    tokio::time::timeout(
                        std::time::Duration::from_secs(15),
                        wayrill_ipc::windows::request(
                            "subscriptions.timezoneChoices",
                            request.params,
                        ),
                    )
                    .await
                    .unwrap_or_else(|_| Err(ApiError::new("TIMEOUT", "Stash search timed out.")))
                } else {
                    let mut lookup = request.params;
                    if let Some(browser) = caller.get_or_init(browser_timezone::caller) {
                        lookup["browser"] = json!(browser);
                    }
                    tokio::time::timeout(
                        std::time::Duration::from_secs(5),
                        wayrill_ipc::windows::request("companion.routes", lookup),
                    )
                    .await
                    .unwrap_or_else(|_| {
                        Err(ApiError::new(
                            "TIMEOUT",
                            "Wayrill is busy. Try again shortly.",
                        ))
                    })
                };
                (request.id, result)
            }
            Err((id, error)) => (id, Err(error)),
        };
        // Do not pass service diagnostic details or private paths into a browser.
        let mut response = match result {
            Ok(result) => json!({"version":1,"id":id,"ok":true,"result":result}),
            Err(error) => json!({"version":1,"id":id,"ok":false,"error":{
                "code":error.code,
                "message":if ["DESKTOP_UNAVAILABLE", "MAIN_UNAVAILABLE", "OUTBOUND_UNAVAILABLE", "TIMEZONE_UNAVAILABLE", "CONFIG_CHANGED"].contains(&error.code.as_str()) { &error.message }
                    else if error.code == "METHOD_NOT_FOUND" { "Update Wayrill to a Companion-compatible build." }
                    else if matches!(error.code.as_str(), "INVALID_REQUEST" | "INVALID_PARAMS" | "UNSUPPORTED") { "Wayrill rejected the request. Reload Companion and refresh this tab." }
                    else if error.code == "TIMEOUT" { "Wayrill is busy. Try again shortly." }
                    else { "Cannot read Wayrill routes. Check the service and Companion setup." }
            }}),
        };
        response["extensionVersion"] = if firefox {
            firefox_release["version"].clone()
        } else {
            extension["version"].clone()
        };
        write_frame(&mut output, &response)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};
    #[test]
    fn companion_launches_only_hash_pinned_staged_helpers() {
        use sha2::{Digest, Sha256};
        let root =
            std::env::temp_dir().join(format!("wayrill-desktop-location-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let app = root.join("wayrill.exe");
        let bytes = b"staged desktop";
        std::fs::write(&app, bytes).unwrap();
        let hash = |bytes: &[u8]| -> String {
            Sha256::digest(bytes)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        };
        let timezone = root.join("timezone");
        std::fs::create_dir_all(&timezone).unwrap();
        let timezone_exe = b"timezone executable";
        let timezone_executable = timezone.join("wayrill-timezone.exe");
        let timezone_name = "timezone/wayrill-timezone.exe";
        std::fs::write(&timezone_executable, timezone_exe).unwrap();
        std::fs::write(
            root.join("binaries.json"),
            serde_json::to_vec(&json!({"version":1,"files":{
                "wayrill.exe":hash(bytes),
                "timezone/wayrill-timezone.exe":hash(timezone_exe)
            }}))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            integrity::verified_from(&root, "wayrill.exe").unwrap(),
            app.canonicalize().unwrap()
        );
        assert_eq!(
            integrity::verified_from(&root, timezone_name).unwrap(),
            timezone_executable.canonicalize().unwrap()
        );
        std::fs::write(&timezone_executable, b"replaced helper").unwrap();
        assert!(integrity::verified_from(&root, timezone_name).is_err());
        std::fs::write(&app, b"replaced desktop").unwrap();
        assert!(integrity::verified_from(&root, "wayrill.exe").is_err());
        assert!(integrity::verified_from(&root, "../wayrill.exe").is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn desktop_children_do_not_hold_browser_pipes() {
        use std::{
            fs,
            sync::mpsc,
            thread,
            time::{Duration, Instant, SystemTime, UNIX_EPOCH},
        };
        const ROLE: &str = "WAYRILL_STDIO_TEST_ROLE";
        const ROOT: &str = "WAYRILL_STDIO_TEST_ROOT";
        let wait = |path: &std::path::Path| {
            let deadline = Instant::now() + Duration::from_secs(15);
            while !path.exists() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            assert!(path.exists(), "Child rendezvous failed");
        };
        if let Ok(role) = std::env::var(ROLE) {
            let root = std::path::PathBuf::from(std::env::var_os(ROOT).unwrap());
            if role == "desktop" {
                assert_eq!(
                    std::env::args().next_back().unwrap(),
                    r#"{"domain":"пример.test","id":"a\\b\"c\\"}"#
                );
                fs::write(root.join("ready"), b"ready").unwrap();
                wait(&root.join("release"));
                fs::write(root.join("exited"), b"exited").unwrap();
            } else {
                use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
                use windows_sys::Win32::{
                    Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS},
                    System::Threading::GetCurrentProcess,
                };
                let mut extra = std::ptr::null_mut();
                assert_ne!(
                    // SAFETY: Duplicate the live stdout handle into this process. extra is a
                    // separate, writable handle slot.
                    unsafe {
                        DuplicateHandle(
                            GetCurrentProcess(),
                            io::stdout().as_raw_handle(),
                            GetCurrentProcess(),
                            &mut extra,
                            0,
                            1,
                            DUPLICATE_SAME_ACCESS,
                        )
                    },
                    0
                );
                // SAFETY: DuplicateHandle transferred this new handle to us.
                let _extra = unsafe { OwnedHandle::from_raw_handle(extra) };
                std::env::set_var(ROLE, "desktop"); // Isolated helper process, no concurrent work.
                desktop::launch(
                    &std::env::current_exe().unwrap(),
                    &[
                        "--exact",
                        "tests::desktop_children_do_not_hold_browser_pipes",
                        r#"{"domain":"пример.test","id":"a\\b\"c\\"}"#,
                    ],
                    false,
                )
                .unwrap();
                wait(&root.join("ready"));
                println!("bridge-finished");
            }
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "wayrill-bridge-pipes-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let mut bridge = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::desktop_children_do_not_hold_browser_pipes",
                "--nocapture",
            ])
            .env(ROLE, "bridge")
            .env(ROOT, &root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut output = bridge.stdout.take().unwrap();
        let (sender, receiver) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut text = String::new();
            let result = output.read_to_string(&mut text).map(|_| text);
            let _ = sender.send(result);
        });
        let eof = receiver.recv_timeout(Duration::from_secs(10));
        // Always release the child, including when a regression retains the pipe.
        fs::write(root.join("release"), b"release").unwrap();
        reader.join().unwrap();
        let status = bridge.wait().unwrap();
        wait(&root.join("exited"));
        fs::remove_dir_all(&root).unwrap();
        assert!(status.success());
        assert!(eof
            .expect("Browser pipe remained open while the desktop was alive")
            .unwrap()
            .contains("bridge-finished"));
    }
    #[test]
    fn chromium_frames_support_multiple_messages_unicode_and_clean_eof() {
        let value = json!({"name":"Выход 🌍"});
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &value).unwrap();
        write_frame(&mut bytes, &value).unwrap();
        let mut reader = bytes.as_slice();
        for _ in 0..2 {
            assert_eq!(
                serde_json::from_slice::<Value>(&read_frame(&mut reader).unwrap().unwrap())
                    .unwrap(),
                value
            );
        }
        assert!(read_frame(&mut reader).unwrap().is_none());
        for bytes in [
            vec![1, 0],
            vec![5, 0, 0, 0, b'{'],
            (MAX_INPUT + 1).to_le_bytes().to_vec(),
        ] {
            assert!(read_frame(&mut bytes.as_slice()).is_err());
        }
    }
    #[test]
    fn failed_browser_hosts_do_not_shift_other_observations() {
        let request = decode(
            br#"{"version":1,"id":18,"method":"routes","params":{
            "hosts":["one.test","bad..host","two.test"],"windows":[
                {"ports":[443],"firstSeen":1,"lastSeen":2},
                {"ports":[80],"firstSeen":3,"lastSeen":4},
                {"ports":[8443],"firstSeen":5,"lastSeen":6}
            ]}}"#,
        )
        .unwrap();
        let lookup: Lookup = serde_json::from_value(request.params).unwrap();
        let rows = lookup.normalized().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows["one.test"].ports, [443]);
        assert_eq!(rows["two.test"].ports, [8443]);
        assert_eq!(rows["two.test"].first_seen, 5);
    }
    #[test]
    fn browser_cannot_forward_privileged_methods_or_extra_parameters() {
        for request in [
            json!({"version":1,"id":1,"method":"core.stop","params":{"hosts":[]}}),
            json!({"version":2,"id":1,"method":"routes","params":{"hosts":[]}}),
            json!({"version":1,"id":1,"method":"routes","params":{"hosts":[],"config":{}}}),
            json!({"version":1,"id":1,"method":"routes","params":{"hosts":[],"browser":"opera"}}),
            json!({"version":1,"id":1,"method":"routes","params":[["example.org"],[],"opera"]}),
            json!({"version":1,"id":1,"method":"routes","params":{"hosts":[],"windows":[{"ports":[443],"firstSeen":1,"lastSeen":2}]}}),
            json!({"version":1,"id":1,"method":"timezone","params":{"url":"https://example.org/"}}),
            json!({"version":1,"id":1,"method":"timezone","params":{"config":{}}}),
            json!({"version":1,"id":1,"method":"timezone","params":{"selection":{"groupId":"g","entryId":"e","version":1,"config":{}}}}),
            json!({"version":1,"id":1,"method":"timezoneChoices","params":{"url":"https://example.org/"}}),
            json!({"version":1,"id":1,"method":"editDomain","params":{"host":"a.test","command":"core.stop"}}),
            json!({"version":1,"id":1,"method":"editDomain","params":{"host":"https://a.test/private"}}),
            json!({"version":1,"id":1,"method":"editDomain","params":{"host":"127.0.0.1"}}),
            json!({"version":1,"id":1,"method":"editDomain","params":{"host":"a.test","filterIds":["a".repeat(161)]}}),
        ] {
            assert!(matches!(
                decode(&serde_json::to_vec(&request).unwrap()),
                Err((1, _))
            ));
        }
        assert!(decode(
            br#"{"version":1,"id":3,"method":"routes","params":{"hosts":["example.org"]}}"#
        )
        .is_ok());
        assert!(decode(br#"{"version":1,"id":3,"method":"timezone","params":{}}"#).is_ok());
        assert!(decode(br#"{"version":1,"id":3,"method":"timezone","params":{"selection":{"groupId":"g","entryId":"e","version":1}}}"#).is_ok());
        let edit = decode(br#"{"version":1,"id":4,"method":"editDomain","params":{"host":"EXAMPLE.org.","filterIds":["b","a","b"]}}"#).unwrap();
        assert_eq!(
            edit.params,
            json!({"host":"example.org","filterIds":["b","a"]})
        );
    }
}
