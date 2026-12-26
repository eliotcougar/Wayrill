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

impl From<&str> for CommandKind {
    fn from(method: &str) -> Self {
        match method {
            "config.validate" => Self::Validate,
            "config.apply" => Self::Apply,
            "config.applyAndStart" => Self::ApplyAndStart,
            "config.refreshOutbounds" => Self::RefreshOutbounds,
            "config.rebuildRouting" => Self::RebuildRouting,
            "core.start" => Self::Start,
            "core.restart" => Self::Restart,
            "core.stop" => Self::Stop,
            "core.stopForUpgrade" => Self::StopForUpgrade,
            "appProtection.set" => Self::SetProtection,
            "startup.set" => Self::SetStartup,
            "routing.diagnosticStart" => Self::StartDiagnostic,
            "outbounds.testStart"
            | "outbounds.testPlanStart"
            | "companion.timezoneStart"
            | "timezone.probeStart" => Self::StartProbe,
            "resources.update" | "resources.ensure" | "resources.uploadCommit" => {
                Self::UpdateResources
            }
            "resources.configure" => Self::ConfigureResources,
            "tun.sharing.repair" => Self::RepairSharing,
            "tun.sharing.restore" | "tun.sharing.keep" => Self::ChangeSharing,
            "tun.adapters.set" => Self::SetAdapter,
            "tun.adapters.remove" => Self::RemoveAdapter,
            "system.capture.setScope" => Self::SetCaptureScope,
            "system.capture.set"
            | "system.capture.clear"
            | "system.capture.restore"
            | "system.capture.keepExternal"
            | "system.capture.restoreAll" => Self::ChangeCapture,
            _ => Self::Other,
        }
    }
}
