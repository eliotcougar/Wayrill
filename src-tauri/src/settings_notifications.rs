//! Windows broadcasts belong to the interactive session. A command can
//! complete without a live event stream, and a service event can originate
//! outside this desktop, so each path must work independently.
use wayrill_protocol::CommandKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notification {
    Scope,
    Environment,
    Proxy,
}
use Notification::*;

pub const REFRESH: &[Notification] = &[Environment, Proxy];
const SCOPE_CHANGED: &[Notification] = &[Scope, Environment, Proxy];

// A failed command may already have restored one channel or recovered an
// interrupted scope switch. Refresh all potentially changed settings even
// when the service couldn't finish the remaining work.
pub fn after_request(method: &str) -> &'static [Notification] {
    use CommandKind::*;
    match CommandKind::from(method) {
        SetCaptureScope => SCOPE_CHANGED,
        ChangeCapture | Stop | Restart | ApplyAndStart | RebuildRouting | RefreshOutbounds => {
            REFRESH
        }
        _ => &[],
    }
}

pub fn on_event(kind: &str) -> &'static [Notification] {
    match kind {
        "system.captureScopeChanged" => SCOPE_CHANGED,
        "system.captureChanged"
        | "system.captureRecovered"
        | "system.captureRecovery"
        | "core.state" => REFRESH,
        _ => &[],
    }
}

pub fn send(notifications: &[Notification]) {
    for notification in notifications {
        match notification {
            Scope => wayrill_ipc::windows::notify_proxy_scope(),
            Environment => wayrill_ipc::windows::refresh_environment(),
            Proxy => wayrill_ipc::windows::refresh_proxy_cache(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_mutations_refresh_the_session_without_an_event_stream() {
        for method in [
            "system.capture.get",
            "system.capture.diagnose",
            "service.snapshot",
        ] {
            assert!(after_request(method).is_empty());
        }
        for method in [
            "system.capture.set",
            "system.capture.restore",
            "system.capture.restoreAll",
            "core.stop",
            "core.restart",
        ] {
            assert_eq!(after_request(method), &[Environment, Proxy]);
        }
        assert_eq!(
            after_request("system.capture.setScope"),
            &[Scope, Environment, Proxy]
        );
    }

    #[test]
    fn service_events_refresh_changes_from_other_clients() {
        assert_eq!(on_event("system.captureScopeChanged"), SCOPE_CHANGED);
        assert_eq!(on_event("system.captureRecovered"), REFRESH);
        assert_eq!(on_event("core.state"), REFRESH);
        assert!(on_event("service.snapshot").is_empty());
    }
}
