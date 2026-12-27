// SPDX-License-Identifier: GPL-3.0-only
use wayrill_capture::{
    address::Address,
    attribution::{AttributionSnapshot, OwnerRow},
    packet::Flow,
    policy::Selector,
    process::{Decision, Kind, ProcessKey},
};

fn flow() -> Flow {
    Flow {
        protocol: 17,
        local: Address {
            ip: "10.0.2.15".parse().unwrap(),
            scope: 0,
        },
        remote: Address {
            ip: "203.0.113.7".parse().unwrap(),
            scope: 0,
        },
        local_port: 50000,
        remote_port: 443,
    }
}
fn selected() -> Decision {
    Decision {
        kind: Kind::Selected,
        udp_bound: 0,
        process: Some(ProcessKey {
            pid: 41,
            started: 100,
        }),
        mask: Some("1".into()),
        service_pending: false,
        application_proof: None,
    }
}
#[test]
fn udp_shared_bind_ambiguity_is_independent_of_destination() {
    let original = selected();
    let flow = flow();
    let rows = [
        OwnerRow {
            local: flow.local,
            port: flow.local_port,
            remote: None,
            remote_port: 0,
            pid: 41,
            module: None,
            udp_bound: 0,
            state: 0,
        },
        OwnerRow {
            local: Address {
                ip: "0.0.0.0".parse().unwrap(),
                scope: 0,
            },
            pid: 42,
            ..OwnerRow {
                local: flow.local,
                port: flow.local_port,
                remote: None,
                remote_port: 0,
                pid: 41,
                module: None,
                udp_bound: 0,
                state: 0,
            }
        },
    ];
    let snapshot = AttributionSnapshot::new(
        &[],
        &rows,
        |pid, _| {
            if pid == 41 {
                Ok(original.clone())
            } else {
                let mut d = Decision::new(Kind::Unselected);
                d.process = Some(ProcessKey { pid, started: 1 });
                Ok(d)
            }
        },
        100,
    )
    .unwrap();
    assert_eq!(snapshot.find(flow).unwrap().kind, Kind::Ambiguous);
    assert_eq!(
        snapshot
            .find(Flow {
                remote_port: 80,
                ..flow
            })
            .unwrap()
            .kind,
        Kind::Ambiguous
    );
    assert!(!snapshot.is_fresh(601, None));
    assert!(!snapshot.is_fresh(100, Some(std::time::Instant::now())));
}
#[test]
fn selector_deserialization_rejects_unknown_unicode_properties() {
    let error =
        serde_json::from_str::<Selector>(r#"{"kind":"process","value":"x","Имя🌍中文نام":true}"#)
            .unwrap_err();
    assert!(error.to_string().contains("Имя🌍中文نام"));
}
