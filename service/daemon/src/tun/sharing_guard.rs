//! Persistent forwarding boundary: shared clients may enter only their assigned
//! tunnel. Socket traffic originated by Xray is unaffected. Only explicit handback
//! records permission to remove the boundary, across coordinator replacement.
use crate::{lifecycle::SharingExit, native::wide, storage};
use serde::{Deserialize, Serialize};
use std::{
    path::Path,
    ptr::{null, null_mut, NonNull},
};
use wayrill_protocol::{ApiError, Result};
use windows_sys::{
    core::GUID,
    Win32::{
        Foundation::{FWP_E_FILTER_NOT_FOUND, HANDLE},
        NetworkManagement::WindowsFilteringPlatform::*,
    },
};

const PROVIDER: GUID = GUID::from_u128(0x9d290f3c_c9d5_485a_a0c0_4bb5da50cfa8);
const SUBLAYER: GUID = GUID::from_u128(0xd0ab4dd3_4878_4d79_aeb2_cda68327f95a);
const FILTERS: [(GUID, GUID, bool); 4] = [
    (
        GUID::from_u128(0x0fb71e56_7a04_4912_a9ab_7822583e9221),
        FWPM_LAYER_IPFORWARD_V4,
        false,
    ),
    (
        GUID::from_u128(0x0fb71e56_7a04_4912_a9ab_7822583e9222),
        FWPM_LAYER_IPFORWARD_V6,
        false,
    ),
    (
        GUID::from_u128(0x0fb71e56_7a04_4912_a9ab_7822583e9223),
        FWPM_LAYER_INBOUND_IPPACKET_V4,
        true,
    ),
    (
        GUID::from_u128(0x0fb71e56_7a04_4912_a9ab_7822583e9224),
        FWPM_LAYER_INBOUND_IPPACKET_V6,
        true,
    ),
];
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Handback {
    Native,
    Disable,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Guard {
    private: String,
    capture: String,
    #[serde(default)]
    release: Option<Handback>,
}
fn path(data: &Path) -> std::path::PathBuf {
    data.join("tun-sharing-barrier.json")
}
fn load(data: &Path) -> Result<Option<Guard>> {
    let value: Option<Guard> = storage::read(&path(data))?;
    if value.as_ref().is_some_and(|g| {
        !super::sharing::valid_guid(&g.private)
            || !super::sharing::valid_guid(&g.capture)
            || g.private == g.capture
    }) {
        return Err(error("Invalid protected sharing barrier identities."));
    }
    Ok(value)
}
pub(super) fn active(data: &Path) -> bool {
    path(data).is_file()
}
pub(super) fn protects(data: &Path, private: &str, capture: &str) -> Result<bool> {
    Ok(load(data)?
        .is_some_and(|g| g.release.is_none() && g.private == private && g.capture == capture))
}
pub(super) fn requested(data: &Path) -> Result<Option<SharingExit>> {
    Ok(load(data)?
        .and_then(|g| g.release)
        .map(|handback| match handback {
            Handback::Native => SharingExit::Native,
            Handback::Disable => SharingExit::Disable,
        }))
}
pub(super) fn request_release(data: &Path, sharing: SharingExit) -> Result<()> {
    let handback = match sharing {
        SharingExit::Native => Handback::Native,
        SharingExit::Disable => Handback::Disable,
        SharingExit::Suspend => {
            return Err(error("Suspension does not authorize native handback."))
        }
    };
    if let Some(mut guard) = load(data)? {
        guard.release = Some(handback);
        storage::write(&path(data), &guard)?;
    }
    Ok(())
}

pub(super) fn arm(data: &Path, private: &str, capture: &str) -> Result<()> {
    let guard = Guard {
        private: private.into(),
        capture: capture.into(),
        release: None,
    };
    // Resolve first; a missing adapter cannot replace an intact barrier.
    let private = super::luid_id(super::guid_luid(private)?);
    storage::write(&path(data), &guard)?;
    replace(Some((private, Policy::Paused)))
}
pub(super) fn set_paused(data: &Path, paused: bool) -> Result<()> {
    let Some(guard) = load(data)? else {
        // Stop and recovery also run on PCs that have never used sharing.
        return if paused {
            Ok(())
        } else {
            Err(error("The sharing protection record is missing."))
        };
    };
    let private = super::luid_id(super::guid_luid(&guard.private)?);
    let policy = if paused {
        Policy::Paused
    } else {
        if guard.release.is_some() {
            return Err(error("Windows sharing is being released."));
        }
        Policy::Forward {
            ipv4: super::luid_id(super::guid_luid(&guard.capture)?),
            ipv6: super::sharing::ipv6_target(data, &guard.private, &guard.capture)?,
        }
    };
    replace(Some((private, policy)))
}
pub(super) fn finish_release(data: &Path) -> Result<()> {
    if requested(data)?.is_some() {
        replace(None)?;
        storage::remove(&path(data))?;
    }
    Ok(())
}
pub(super) fn cancel_release(data: &Path) -> Result<()> {
    if let Some(mut guard) = load(data)? {
        if guard.release.take().is_some() {
            storage::write(&path(data), &guard)?;
        }
    }
    Ok(())
}
pub(super) fn clear_retired(data: &Path) -> Result<()> {
    replace(None)?;
    storage::remove(&path(data))
}
fn error(message: impl Into<String>) -> ApiError {
    ApiError::new("ICS_PROTECTION", message)
}
fn check(code: u32) -> Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(error(format!("Windows sharing protection failed (0x{code:08X}). The previous forwarding barrier was preserved.")))
    }
}
struct Engine(HANDLE);
impl Drop for Engine {
    fn drop(&mut self) {
        // SAFETY: This wrapper owns the engine session. The transaction finishes before the handle
        // is closed.
        unsafe {
            FwpmEngineClose0(self.0);
        }
    }
}
struct Filter(NonNull<FWPM_FILTER0>);
impl Drop for Filter {
    fn drop(&mut self) {
        let mut allocation = self.0.as_ptr().cast();
        // SAFETY: the successful filter query transfers one WFP allocation.
        unsafe { FwpmFreeMemory0(&mut allocation) };
    }
}
fn equal(a: GUID, b: GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}
impl Engine {
    fn open() -> Result<Self> {
        let mut handle = null_mut();
        // SAFETY: The local engine uses default authentication inputs and a writable handle output.
        unsafe {
            check(FwpmEngineOpen0(null(), 10, null(), null(), &mut handle))?;
        }
        Ok(Self(handle))
    }
    fn owned_filter(&self, key: GUID, layer: GUID) -> Result<Option<Filter>> {
        let mut old = null_mut();
        // SAFETY: The key is a fixed GUID and old receives an allocation owned by Filter on
        // success.
        let code = unsafe { FwpmFilterGetByKey0(self.0, &key, &mut old) };
        if code == FWP_E_FILTER_NOT_FOUND as u32 {
            return Ok(None);
        }
        check(code)?;
        let old =
            Filter(NonNull::new(old).ok_or_else(|| error("Windows returned no sharing filter."))?);
        // SAFETY: old owns the query result and its nested provider key.
        let filter = unsafe { old.0.as_ref() };
        // SAFETY: The optional GUID is part of the WFP allocation retained by old.
        let provider = unsafe { filter.providerKey.as_ref() };
        let owned = provider.is_some_and(|key| equal(*key, PROVIDER))
            && equal(filter.subLayerKey, SUBLAYER)
            && equal(filter.layerKey, layer)
            && filter.action.r#type == FWP_ACTION_BLOCK;
        if !owned {
            return Err(error(
                "Sharing protection filters changed outside Wayrill; they were preserved.",
            ));
        }
        Ok(Some(old))
    }
}

impl Filter {
    fn matches(&self, private: u64, target: Option<u64>) -> bool {
        // SAFETY: the WFP result owns the filter and its complete condition array.
        let filter = unsafe { self.0.as_ref() };
        let count = if target.is_some() { 2 } else { 1 };
        if filter.numFilterConditions != count
            || filter.filterCondition.is_null()
            || filter.flags & FWPM_FILTER_FLAG_PERSISTENT == 0
            || filter.flags & FWPM_FILTER_FLAG_DISABLED != 0
        {
            return false;
        }
        // SAFETY: count is the validated array length from WFP. Its storage lives with self.
        let conditions =
            unsafe { std::slice::from_raw_parts(filter.filterCondition, count as usize) };
        let contains = |key, comparison, expected| {
            conditions.iter().any(|c| {
                if !equal(c.fieldKey, key)
                    || c.matchType != comparison
                    || c.conditionValue.r#type != FWP_UINT64
                {
                    return false;
                }
                // SAFETY: the union tag selects a WFP-owned UINT64 pointer, checked for null.
                (unsafe { c.conditionValue.Anonymous.uint64.as_ref() }) == Some(&expected)
            })
        };
        contains(FWPM_CONDITION_IP_LOCAL_INTERFACE, FWP_MATCH_EQUAL, private)
            && target.is_none_or(|luid| {
                contains(
                    FWPM_CONDITION_IP_FORWARD_INTERFACE,
                    FWP_MATCH_NOT_EQUAL,
                    luid,
                )
            })
    }
}

// With no permitted target, block the whole private interface at that layer.
// During cutover also block local delivery to the Windows ICS DNS proxy.
#[derive(Clone, Copy)]
pub(super) enum Policy {
    Paused,
    Forward { ipv4: u64, ipv6: Option<u64> },
}

impl Policy {
    fn needs_filter(self, ingress: bool) -> bool {
        !ingress || matches!(self, Self::Paused)
    }

    fn target(self, layer: GUID) -> Option<u64> {
        match self {
            Self::Paused => None,
            Self::Forward { ipv6, .. } if equal(layer, FWPM_LAYER_IPFORWARD_V6) => ipv6,
            Self::Forward { ipv4, .. } => Some(ipv4),
        }
    }

    pub(super) fn verified(self, private: u64) -> Result<bool> {
        let engine = Engine::open()?;
        for (key, layer, ingress) in FILTERS {
            let found = engine.owned_filter(key, layer)?;
            let correct = if self.needs_filter(ingress) {
                found.is_some_and(|f| f.matches(private, self.target(layer)))
            } else {
                found.is_none()
            };
            if !correct {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn replace(interfaces: Option<(u64, Policy)>) -> Result<()> {
    let engine = Engine::open()?;
    // SAFETY: This live engine has no pending transaction. Commit or abort below ends this one.
    unsafe {
        check(FwpmTransactionBegin0(engine.0, 0))?;
    }
    let result = (|| {
        let mut name = wide("Wayrill sharing protection");
        let mut provider_key = PROVIDER;
        if interfaces.is_some() {
            let provider = FWPM_PROVIDER0 {
                providerKey: PROVIDER,
                flags: FWPM_PROVIDER_FLAG_PERSISTENT,
                displayData: FWPM_DISPLAY_DATA0 {
                    name: name.as_mut_ptr(),
                    ..Default::default()
                },
                ..Default::default()
            };
            // SAFETY: The initialized provider and its terminated display name remain live until
            // WFP copies them.
            let code = unsafe { FwpmProviderAdd0(engine.0, &provider, null_mut()) };
            if code != 0x80320009 {
                check(code)?;
            }
            let sublayer = FWPM_SUBLAYER0 {
                subLayerKey: SUBLAYER,
                flags: FWPM_SUBLAYER_FLAG_PERSISTENT,
                providerKey: &mut provider_key,
                weight: u16::MAX,
                displayData: FWPM_DISPLAY_DATA0 {
                    name: name.as_mut_ptr(),
                    ..Default::default()
                },
                ..Default::default()
            };
            // SAFETY: The provider GUID and terminated name back the sublayer throughout this
            // synchronous add.
            let code = unsafe { FwpmSubLayerAdd0(engine.0, &sublayer, null_mut()) };
            if code != 0x80320009 {
                check(code)?;
            }
        }
        for (key, layer, ingress) in FILTERS {
            if engine.owned_filter(key, layer)?.is_some() {
                // SAFETY: The key was verified in this transaction and lives through deletion.
                unsafe {
                    check(FwpmFilterDeleteByKey0(engine.0, &key))?;
                }
            }
            if let Some((mut private, policy)) = interfaces.filter(|(_, p)| p.needs_filter(ingress))
            {
                let mut target = policy.target(layer);
                let mut conditions = [
                    FWPM_FILTER_CONDITION0 {
                        fieldKey: FWPM_CONDITION_IP_LOCAL_INTERFACE,
                        matchType: FWP_MATCH_EQUAL,
                        ..Default::default()
                    },
                    FWPM_FILTER_CONDITION0 {
                        fieldKey: FWPM_CONDITION_IP_FORWARD_INTERFACE,
                        matchType: FWP_MATCH_NOT_EQUAL,
                        ..Default::default()
                    },
                ];
                conditions[0].conditionValue.r#type = FWP_UINT64;
                conditions[0].conditionValue.Anonymous.uint64 = &mut private;
                if let Some(capture) = &mut target {
                    conditions[1].conditionValue.r#type = FWP_UINT64;
                    conditions[1].conditionValue.Anonymous.uint64 = capture;
                }
                let mut filter = FWPM_FILTER0 {
                    filterKey: key,
                    flags: FWPM_FILTER_FLAG_PERSISTENT,
                    providerKey: &mut provider_key,
                    layerKey: layer,
                    subLayerKey: SUBLAYER,
                    numFilterConditions: if target.is_some() { 2 } else { 1 },
                    filterCondition: conditions.as_mut_ptr(),
                    displayData: FWPM_DISPLAY_DATA0 {
                        name: name.as_mut_ptr(),
                        ..Default::default()
                    },
                    ..Default::default()
                };
                filter.action.r#type = FWP_ACTION_BLOCK;
                filter.weight.r#type = FWP_UINT8;
                filter.weight.Anonymous.uint8 = 15;
                // SAFETY: The count selects one or two initialized conditions. The referenced
                // UINT64 values, name and provider GUID outlive the synchronous filter copy.
                unsafe {
                    check(FwpmFilterAdd0(engine.0, &filter, null_mut(), null_mut()))?;
                }
            }
        }
        // SAFETY: The engine owns the transaction begun above and is still open.
        unsafe { check(FwpmTransactionCommit0(engine.0)) }
    })();
    if result.is_err() {
        // SAFETY: The same live engine can abort the transaction if it is still pending.
        unsafe {
            FwpmTransactionAbort0(engine.0);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_clients_can_only_reach_the_capture_interface_for_their_family() {
        let ipv4 = Policy::Forward {
            ipv4: 22,
            ipv6: None,
        };
        let dual = Policy::Forward {
            ipv4: 22,
            ipv6: Some(33),
        };
        for (_, layer, ingress) in FILTERS {
            assert!(Policy::Paused.needs_filter(ingress));
            assert_eq!(Policy::Paused.target(layer), None);
            assert_eq!(dual.needs_filter(ingress), !ingress);
        }
        assert_eq!(ipv4.target(FWPM_LAYER_IPFORWARD_V6), None);
        assert_eq!(dual.target(FWPM_LAYER_IPFORWARD_V4), Some(22));
        assert_eq!(dual.target(FWPM_LAYER_IPFORWARD_V6), Some(33));
    }

    #[test]
    fn handback_permission_survives_restart_and_suspension_cannot_grant_it() {
        let data = std::env::temp_dir().join(format!(
            "wayrill-sharing-{}",
            crate::tun::random_id().unwrap()
        ));
        std::fs::create_dir_all(&data).unwrap();
        let guard = Guard {
            private: "11111111-1111-4111-8111-111111111111".into(),
            capture: "22222222-2222-4222-8222-222222222222".into(),
            release: None,
        };
        storage::write(&path(&data), &guard).unwrap();
        assert!(protects(&data, &guard.private, &guard.capture).unwrap());
        assert!(!protects(&data, &guard.capture, &guard.private).unwrap());
        assert_eq!(requested(&data).unwrap(), None);
        assert!(request_release(&data, SharingExit::Suspend).is_err());
        assert_eq!(requested(&data).unwrap(), None);
        request_release(&data, SharingExit::Native).unwrap();
        assert!(!protects(&data, &guard.private, &guard.capture).unwrap());
        assert_eq!(requested(&data).unwrap(), Some(SharingExit::Native));
        request_release(&data, SharingExit::Disable).unwrap();
        assert_eq!(requested(&data).unwrap(), Some(SharingExit::Disable));
        let mut legacy: serde_json::Value = storage::read(&path(&data)).unwrap().unwrap();
        assert_eq!(legacy["release"], "disable");
        legacy["release"] = serde_json::json!("suspend");
        storage::write(&path(&data), &legacy).unwrap();
        assert!(requested(&data).is_err());
        std::fs::remove_dir_all(data).unwrap();
    }
}
