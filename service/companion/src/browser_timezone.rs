use serde::Deserialize;
use serde_json::{json, Value};
use std::{os::windows::process::CommandExt, process::Command};
use wayrill_protocol::{ApiError, Result};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Set {
    pub policy: wayrill_protocol::companion::Policy,
    pub expected_revision: u64,
}
impl Set {
    pub fn validate(&self) -> Result<()> {
        self.policy.validate()
    }
}
fn helper() -> Result<std::path::PathBuf> {
    crate::integrity::verified("timezone/wayrill-timezone.exe").map_err(|_| {
        ApiError::new(
            "TIMEZONE_UNAVAILABLE",
            "Update Wayrill to use native browser timezones.",
        )
    })
}
fn native(args: &[&str]) -> Result<Value> {
    let helper = helper()?;
    let mut command = Command::new(&helper);
    if let Some(directory) = helper.parent() {
        command.current_dir(directory);
    }
    let output = command
        .args(args)
        .creation_flags(0x08000000)
        .output()
        .map_err(|e| ApiError::io("Run native timezone bridge", e))?;
    if !output.status.success() {
        return Err(ApiError::new("TIMEZONE_UNAVAILABLE", format!("Native browser timezone could not be applied (Windows error {}). Restart the browser and try again.", output.status.code().unwrap_or(-1))));
    }
    if output.stdout.is_empty() {
        Ok(json!({}))
    } else {
        serde_json::from_slice(&output.stdout)
            .map_err(|_| ApiError::new("TIMEZONE_UNAVAILABLE", "Invalid native browser identity."))
    }
}
pub fn caller() -> Option<wayrill_protocol::companion::Browser> {
    use wayrill_protocol::companion::Browser;
    let identity = native(&["--identify"]).ok()?;
    let name = std::path::Path::new(identity["path"].as_str()?)
        .file_name()?
        .to_str()?;
    let family = Browser::executable(name);
    (family != Browser::Other).then_some(family)
}
pub async fn request(method: &str, params: Value) -> Result<Value> {
    if method == "timezoneNotify" {
        return native(&["--notify"]);
    }
    let browser = native(&["--identify"])?;
    let (method, input) = if method == "timezoneSet" {
        let input: Set = wayrill_protocol::params(params)?;
        input.validate()?;
        (
            "companion.timezoneSet",
            json!({"browser":browser,"policy":input.policy,"expectedRevision":input.expected_revision}),
        )
    } else {
        ("companion.timezoneGet", json!({"browser":browser}))
    };
    // Saving intent is quick; native reconciliation runs independently. Keep
    // the response within the browser's deadline if the service is unavailable.
    let mut state = tokio::time::timeout(
        std::time::Duration::from_secs(8),
        wayrill_ipc::windows::request(method, input),
    )
    .await
    .map_err(|_| {
        ApiError::new(
            "TIMEZONE_UNAVAILABLE",
            "Wayrill is busy. The saved preference will be retried automatically.",
        )
    })??;
    // The service supervises applications even when Companion is absent.
    // This read-only query supports confirmation of the Off choice.
    if state["mode"] == "off" {
        state["systemZone"] = native(&["--system-zone"])?["systemZone"].clone();
    }
    Ok(state)
}
