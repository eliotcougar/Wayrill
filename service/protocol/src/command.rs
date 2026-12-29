/// Groups wire methods that need coordinated handling across IPC, service
/// admission and desktop notifications. Dispatch and validation still use the
/// exact wire name. Other methods have no special scheduling requirements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandKind {
    Validate,
    Apply,
    ApplyAndStart,
    RefreshOutbounds,
    RebuildRouting,
    Start,
    Restart,
    Stop,
    StopForUpgrade,
    SetProtection,
    SetStartup,
    StartDiagnostic,
    StartProbe,
    UpdateResources,
    ConfigureResources,
    RepairSharing,
    ChangeSharing,
    SetAdapter,
    RemoveAdapter,
    SetCaptureScope,
    ChangeCapture,
    Other,
}

/// Only commands with a receipt can reconcile an unknown outcome by ticket.
/// A non-ticketed write must use its own recovery protocol before retrying.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Query,
    Once,
    Routing,
    Diagnostic,
}

macro_rules! commands {
    ($($name:literal => $kind:ident, $delivery:ident, $client:ident;)+) => {
        pub fn command_policy(method: &str) -> Option<(CommandKind, Delivery)> {
            match method {
                $($name => Some((CommandKind::$kind, Delivery::$delivery)),)+
                _ => None,
            }
        }
    }
}

// Consumer names drive the desktop contract. Authentication and authorization
// remain in the pipe server. wayrillctl can exercise any registered method.
commands! {
    "appProtection.get" => Other, Query, Desktop;
    "appProtection.set" => SetProtection, Once, Desktop;
    "browserTimezone.add" => Other, Once, Desktop;
    "browserTimezone.list" => Other, Query, Desktop;
    "browserTimezone.refresh" => Other, Once, Desktop;
    "browserTimezone.remove" => Other, Once, Desktop;
    "browserTimezone.set" => Other, Once, Desktop;
    "companion.routes" => Other, Query, Companion;
    "companion.timezoneGet" => Other, Query, Companion;
    "companion.timezoneSet" => Other, Once, Companion;
    "companion.timezoneStart" => StartProbe, Once, Companion;
    "config.apply" => Apply, Routing, Desktop;
    "config.applyAndStart" => ApplyAndStart, Routing, Desktop;
    "config.get" => Other, Query, Desktop;
    "config.rebuildRouting" => RebuildRouting, Routing, Desktop;
    "config.refreshOutbounds" => RefreshOutbounds, Routing, Desktop;
    "config.validate" => Validate, Once, Desktop;
    "core.prepareUpgrade" => StopForUpgrade, Once, Installer;
    "core.restart" => Restart, Routing, Desktop;
    "core.start" => Start, Routing, Desktop;
    "core.stop" => Stop, Routing, Desktop;
    "core.stopForUpgrade" => StopForUpgrade, Once, Installer;
    "events.subscribe" => Other, Once, Bridge;
    "outbounds.interfaces" => Other, Query, Desktop;
    "outbounds.testCancel" => Other, Once, Desktop;
    "outbounds.testGet" => Other, Query, Desktop;
    "outbounds.testPlanStart" => StartProbe, Once, Desktop;
    "outbounds.testStart" => StartProbe, Once, Desktop;
    "pool.bind" => Other, Once, Desktop;
    "pool.disconnect" => Other, Once, Desktop;
    "pool.enroll" => Other, Once, Desktop;
    "pool.preview" => Other, Once, Desktop;
    "pool.previewResult" => Other, Query, Desktop;
    "pool.refresh" => Other, Once, Desktop;
    "pool.setInterval" => Other, Once, Desktop;
    "pool.status" => Other, Query, Desktop;
    "privateForwarding.import" => Other, Once, Desktop;
    "privateForwarding.list" => Other, Query, Desktop;
    "privateForwarding.port" => Other, Once, Desktop;
    "privateForwarding.remove" => Other, Once, Desktop;
    "privateForwarding.start" => Other, Once, Desktop;
    "privateForwarding.stop" => Other, Once, Desktop;
    "resources.browse" => Other, Once, Desktop;
    "resources.browseCancel" => Other, Once, Desktop;
    "resources.browseGet" => Other, Query, Desktop;
    "resources.configure" => ConfigureResources, Once, Desktop;
    "resources.ensure" => UpdateResources, Once, Desktop;
    "resources.scheduleVersion" => Other, Query, Desktop;
    "resources.status" => Other, Query, Desktop;
    "resources.update" => UpdateResources, Once, Desktop;
    "resources.uploadBegin" => Other, Once, Desktop;
    "resources.uploadCancel" => Other, Once, Desktop;
    "resources.uploadChunk" => Other, Once, Desktop;
    "resources.uploadCommit" => UpdateResources, Once, Desktop;
    "resources.uploadPrepare" => Other, Once, Desktop;
    "routing.activity" => Other, Query, Desktop;
    "routing.diagnosticCancel" => Other, Once, Desktop;
    "routing.diagnosticGet" => Other, Query, Desktop;
    "routing.diagnosticPrepare" => Other, Once, Desktop;
    "routing.diagnosticStart" => StartDiagnostic, Diagnostic, Desktop;
    "routing.log" => Other, Query, Desktop;
    "service.activity" => Other, Query, Bridge;
    "service.hello" => Other, Query, Desktop;
    "service.operationGet" => Other, Query, Desktop;
    "service.operationPrepare" => Other, Once, Desktop;
    "service.status" => Other, Query, Desktop;
    "service.sync" => Other, Query, Desktop;
    "startup.set" => SetStartup, Once, Desktop;
    "subscriptions.cancel" => Other, Once, Desktop;
    "subscriptions.job" => Other, Query, Desktop;
    "subscriptions.prepareRun" => Other, Once, Desktop;
    "subscriptions.read" => Other, Query, Desktop;
    "subscriptions.replace" => Other, Once, Desktop;
    "subscriptions.run" => Other, Once, Desktop;
    "subscriptions.status" => Other, Query, Desktop;
    "subscriptions.timezoneChoices" => Other, Query, Desktop;
    "subscriptions.uploadAbort" => Other, Once, Desktop;
    "subscriptions.uploadChunk" => Other, Once, Desktop;
    "subscriptions.uploadCommit" => Other, Once, Desktop;
    "subscriptions.uploadPrepare" => Other, Once, Desktop;
    "subscriptions.uploadStart" => Other, Once, Desktop;
    "system.capture.clear" => ChangeCapture, Once, Desktop;
    "system.capture.diagnose" => Other, Once, Desktop;
    "system.capture.get" => Other, Query, Desktop;
    "system.capture.keepExternal" => ChangeCapture, Once, Desktop;
    "system.capture.restore" => ChangeCapture, Once, Desktop;
    "system.capture.restoreAll" => ChangeCapture, Once, Desktop;
    "system.capture.set" => ChangeCapture, Once, Desktop;
    "system.capture.setScope" => SetCaptureScope, Once, Desktop;
    "timezone.probeStart" => StartProbe, Once, Desktop;
    "traffic.dns" => Other, Query, Desktop;
    "traffic.resetDns" => Other, Once, Desktop;
    "traffic.endpoints" => Other, Query, Desktop;
    "traffic.get" => Other, Query, Desktop;
    "traffic.history" => Other, Query, Desktop;
    "traffic.reset" => Other, Once, Desktop;
    "traffic.resetPriority" => Other, Once, Desktop;
    "tun.adapters.get" => Other, Query, Desktop;
    "tun.adapters.remove" => RemoveAdapter, Once, Desktop;
    "tun.adapters.set" => SetAdapter, Once, Desktop;
    "tun.interfaces" => Other, Query, Desktop;
    "tun.sharing.get" => Other, Query, Desktop;
    "tun.sharing.health" => Other, Query, Desktop;
    "tun.sharing.keep" => ChangeSharing, Once, Desktop;
    "tun.sharing.repair" => RepairSharing, Once, Desktop;
    "tun.sharing.restore" => ChangeSharing, Once, Desktop;
    "windows.catalog" => Other, Query, Desktop;
    "windows.describeExecutable" => Other, Query, Desktop;
    "windows.loopback.get" => Other, Query, Desktop;
    "windows.loopback.set" => Other, Once, Desktop;
}

impl From<&str> for CommandKind {
    fn from(method: &str) -> Self {
        command_policy(method).map_or(Self::Other, |(kind, _)| kind)
    }
}
