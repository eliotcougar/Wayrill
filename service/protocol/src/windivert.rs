/// Upstream uses WinDivert today and used versioned registration names in 1.x.
pub fn service_name(name: &str) -> bool {
    let Some(prefix) = name.get(..9) else {
        return false;
    };
    if !prefix.eq_ignore_ascii_case("WinDivert") || name.len() > 24 {
        return false;
    }
    let suffix = &name[9..];
    suffix.is_empty()
        || suffix.split_once('.').is_some_and(|(major, minor)| {
            [major, minor]
                .into_iter()
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        })
}

pub const REMOVE_EXTERNAL_FLAG: &str = "--uninstall-external-windivert";
pub const REGISTRATION_CHANGED: u32 = 2;
pub const REMOVAL_PENDING: u32 = 3;
