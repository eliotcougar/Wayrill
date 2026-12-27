//! The caller chooses a role. Only the packet-bearing roles can pass extra handles.
use super::{
    routing_budget, DnsIpc, Events, OutputMode, PacketEnds, PacketRouter, DEFAULT_JOB_BYTES, MIB,
};
use std::{path::Path, sync::Arc};

pub(crate) enum AdapterRole {
    Host {
        events: Arc<Events>,
        generation: u64,
    },
    Ics,
}

pub(crate) enum Role<'a> {
    Proxy,
    SystemSettings,
    Subscription,
    ResolveZone,
    ManagedApply,
    FakeDns,
    Control {
        assets: &'a Path,
    },
    Diagnose {
        assets: &'a Path,
    },
    Validate {
        assets: &'a Path,
    },
    Standalone,
    Routing {
        assets: &'a Path,
        dns: DnsIpc<'a>,
        router: Option<&'a PacketRouter>,
        events: Arc<Events>,
        generation: u64,
    },
    Adapter {
        assets: &'a Path,
        adapter: AdapterRole,
        packets: &'a PacketEnds,
        reuse_settings: bool,
    },
}

pub(super) struct Launch<'a> {
    pub arguments: &'static str,
    pub mode: OutputMode,
    pub processes: u32,
    pub memory: usize,
    pub desktop: bool,
    pub component: Option<&'static str>,
    pub report_job: Option<&'static str>,
    pub events: Option<(Arc<Events>, u64)>,
    pub assets: &'a Path,
    pub packets: Option<&'a PacketEnds>,
    pub sharing: Option<&'a (String, PacketEnds)>,
    pub metadata: Option<&'a str>,
    pub priority: Option<&'a str>,
    pub dns: DnsIpc<'a>,
    pub reuse_settings: bool,
}

impl<'a> Role<'a> {
    pub(super) fn prepare(self, directory: &'a Path) -> Launch<'a> {
        use OutputMode::{Core, Private, Reply};
        let worker = |arguments, mode| Launch {
            arguments,
            mode,
            processes: 1,
            memory: DEFAULT_JOB_BYTES,
            desktop: false,
            component: None,
            report_job: None,
            events: None,
            assets: directory,
            packets: None,
            sharing: None,
            metadata: None,
            priority: None,
            dns: DnsIpc::default(),
            reuse_settings: false,
        };
        let xray = || Launch {
            component: Some("Xray"),
            ..worker("run -format json -config stdin:", Core)
        };
        match self {
            Self::Proxy => worker("--proxy-helper", Reply(512 * 1024)),
            Self::SystemSettings => Launch {
                processes: 2, // Permit the worker's bounded netsh child.
                ..worker("--system-settings-helper", Reply(512 * 1024))
            },
            Self::Subscription => Launch {
                memory: 1536 * MIB,
                report_job: Some("subscription-worker"),
                ..worker("--subscription-worker", Reply(256 * MIB))
            },
            Self::ResolveZone => worker("--resolve-zone", Reply(256 * MIB)),
            Self::ManagedApply => Launch {
                desktop: true,
                ..worker("--managed-apply", Private)
            },
            Self::FakeDns => Launch {
                component: Some("FakeDNS"),
                ..worker("wayrill-fakedns", Private)
            },
            Self::Control { assets } => Launch {
                assets,
                ..worker("wayrill-control", Private)
            },
            Self::Diagnose { assets } => Launch {
                assets,
                ..worker("wayrill-diagnose", Reply(256 * MIB))
            },
            Self::Validate { assets } => Launch {
                assets,
                ..worker("run -test -format json -config stdin:", Core)
            },
            Self::Standalone => xray(),
            Self::Routing {
                assets,
                dns,
                router,
                events,
                generation,
            } => Launch {
                assets,
                dns,
                packets: router.and_then(|r| r.host.as_ref()),
                sharing: router.and_then(|r| r.sharing.as_ref()),
                metadata: router.and_then(|r| r.metadata.as_deref()),
                priority: router.and_then(|r| r.priority.as_deref()),
                events: Some((events, generation)),
                memory: crate::diagnostics::core::performance().map_or(DEFAULT_JOB_BYTES, |p| {
                    routing_budget(
                        p.PhysicalTotal * p.PageSize,
                        p.CommitLimit.saturating_sub(p.CommitTotal) * p.PageSize,
                    )
                }),
                ..xray()
            },
            Self::Adapter {
                assets,
                adapter,
                packets,
                reuse_settings,
            } => {
                let (component, events) = match adapter {
                    AdapterRole::Host { events, generation } => ("TUN", Some((events, generation))),
                    AdapterRole::Ics => ("ICS TUN", None),
                };
                Launch {
                    assets,
                    component: Some(component),
                    events,
                    packets: Some(packets),
                    reuse_settings,
                    ..worker("wayrill-adapter", Core)
                }
            }
        }
    }
}
