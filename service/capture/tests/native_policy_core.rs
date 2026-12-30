// SPDX-License-Identifier: GPL-3.0-only
use wayrill_capture::{
    process::{ProcessInfo, ProcessKey},
    services::{ServiceInfo, ServiceSnapshot},
};

#[test]
fn loopback_versions_preserve_the_existing_lowercase_hex_encoding() {
    let entries =
        std::collections::BTreeMap::from([("S-1-15-2-456".into(), 0), ("S-1-15-2-123".into(), 4)]);
    assert_eq!(
        wayrill_capture::native::loopback::version(&entries).unwrap(),
        "05c51f375844a661f4c7ef29bbb15ef805ce8e3f726d7fccb5149431acd673a4"
    );
}

#[test]
fn shared_service_resolution_requires_exact_process_generation() {
    let process = ProcessInfo {
        key: ProcessKey {
            pid: 41,
            started: 100,
        },
        parent_pid: 0,
        name: "svchost.exe".into(),
        path: None,
        exited: None,
        sequence: 0,
        parent_sequence: 0,
        saw_start_event: false,
        package: Some(String::new()),
    };
    let services = [
        ServiceInfo {
            name: "Dnscache".into(),
            display_name: "DNS".into(),
            pid: 41,
        },
        ServiceInfo {
            name: "BITS".into(),
            display_name: "BITS".into(),
            pid: 41,
        },
    ];
    let snapshot = ServiceSnapshot::new(
        &services,
        std::slice::from_ref(&process),
        &["dnscache".into()],
    );
    assert!(snapshot.has_shared_selection());
    let single = ServiceSnapshot::new(&services[..1], [&process], &["dnscache".into()]);
    assert!(!single.has_shared_selection());
    assert_eq!(single.resolve(process.key, None), Some("Dnscache"));
    assert!(snapshot.needs_module(41));
    assert_eq!(snapshot.resolve(process.key, None), None);
    assert_eq!(
        snapshot.resolve(process.key, Some("dnsCACHE")),
        Some("Dnscache")
    );
    assert_eq!(
        snapshot.resolve(
            ProcessKey {
                started: 101,
                ..process.key
            },
            Some("Dnscache")
        ),
        None
    );
    assert!(!snapshot.contains_selected(ProcessKey {
        started: 101,
        ..process.key
    }));
}
