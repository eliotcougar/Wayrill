// SPDX-License-Identifier: GPL-3.0-only
use std::sync::Arc;
use wayrill_capture::{
    policy::{Identity, Selector, SharedPolicy},
    process::{Kind, Presence, ProcessInfo, ProcessKey, ProcessTree},
    text,
};

fn selector(kind: &str, value: &str, mode: &str, children: bool) -> Selector {
    Selector {
        kind: kind.into(),
        value: value.into(),
        mode: mode.into(),
        children,
        enabled: true,
    }
}
fn policy(selectors: Vec<Selector>) -> Arc<SharedPolicy> {
    Arc::new(SharedPolicy::new(&[selectors], &["0".into(), "1".into()]).unwrap())
}
fn client() -> Identity {
    Identity::new("client.exe", Some("C:\\apps\\client.exe"), Some(""))
}
fn process(pid: u32, started: i64, parent: u32, name: &str) -> ProcessInfo {
    ProcessInfo {
        key: ProcessKey { pid, started },
        parent_pid: parent,
        name: name.into(),
        path: Some(format!("C:\\apps\\{name}")),
        exited: None,
        sequence: 0,
        parent_sequence: 0,
        saw_start_event: true,
        package: Some("".into()),
    }
}
trait TestSnapshot {
    fn update(
        &mut self,
        observations: impl IntoIterator<Item = ProcessInfo>,
        observed_at: i64,
    ) -> wayrill_capture::Result<()>;
}

impl TestSnapshot for ProcessTree {
    fn update(
        &mut self,
        observations: impl IntoIterator<Item = ProcessInfo>,
        observed_at: i64,
    ) -> wayrill_capture::Result<()> {
        let observations: Vec<_> = observations.into_iter().collect();
        let live: std::collections::HashSet<_> = observations
            .iter()
            .filter(|p| p.exited.is_none())
            .map(|p| p.key)
            .collect();
        self.ingest(observations);
        self.reconcile_presence(observed_at, |key| {
            if live.contains(&key) {
                Presence::Present
            } else {
                Presence::Unknown
            }
        });
        self.refresh(observed_at)
    }
}

#[test]
fn loss_reconciliation_keeps_proven_ancestry_and_blocks_gap_generations() {
    let rules = policy(vec![selector("process", "parent", "name", true)]);
    let mut tree = ProcessTree::new(Some(rules), []);
    let mut parent = process(100, 1000, 0, "parent.exe");
    parent.exited = Some(1400);
    let child = process(101, 1200, 100, "child.exe");
    tree.update([parent, child.clone()], 1500).unwrap();
    assert_eq!(
        tree.decide(child.key, 900, None).unwrap().kind,
        Kind::Selected
    );

    // Complete polling after loss must not invent a missing start/ancestry
    // event or reset the observation epoch, even for a directly matching name.
    let mut gap = process(102, 1600, 100, "parent.exe");
    gap.saw_start_event = false;
    tree.update([child.clone(), gap.clone()], 1700).unwrap();
    assert_eq!(
        tree.decide(child.key, 900, None).unwrap().kind,
        Kind::Selected
    );
    assert_eq!(
        tree.decide(gap.key, 900, None).unwrap().kind,
        Kind::Unresolved
    );
    let descendant = process(103, 1650, 102, "child.exe");
    tree.update([descendant.clone()], 1700).unwrap();
    assert_eq!(
        tree.decide(descendant.key, 900, None).unwrap().kind,
        Kind::Unresolved
    );
}
#[test]
fn process_history_budget_accounts_for_string_capacity() {
    let mut tree = ProcessTree::new(None, []);
    let mut info = process(1, 100, 0, "large.exe");
    info.path = Some(String::with_capacity(64 * 1024 * 1024 + 1));
    assert!(tree
        .update([info], 200)
        .unwrap_err()
        .to_string()
        .contains("capacity"));
}
#[test]
fn shared_service_host_pending_decision_does_not_poison_resolved_service_cache() {
    use wayrill_capture::{
        process_decisions::ProcessDecisions,
        services::{ServiceInfo, ServiceSnapshot},
    };
    let rules = policy(vec![selector("service", "DnsClient", "name", false)]);
    let mut tree = ProcessTree::new(Some(rules), []);
    tree.update([process(100, 1000, 0, "svchost.exe")], 1000)
        .unwrap();
    let services = ServiceSnapshot::new(
        &[
            ServiceInfo {
                name: "DnsClient".into(),
                display_name: String::new(),
                pid: 100,
            },
            ServiceInfo {
                name: "OtherService".into(),
                display_name: String::new(),
                pid: 100,
            },
        ],
        tree.processes(),
        &["DnsClient".into()],
    );
    let mut decisions = ProcessDecisions::new(&tree, 0, Some(&services));
    assert!(decisions.current(100, None).unwrap().service_pending);
    assert_eq!(
        decisions.current(100, Some("dnsclient")).unwrap().kind,
        Kind::Selected
    );
    assert_eq!(
        decisions
            .current(100, Some("OtherService"))
            .unwrap()
            .mask
            .as_deref(),
        Some("0")
    );
    assert!(
        decisions
            .current(100, Some("unknown-module"))
            .unwrap()
            .service_pending
    );
    assert_eq!(
        decisions.current(100, Some("DnsClient")).unwrap().kind,
        Kind::Selected
    );
}

#[test]
fn tuns_report_the_combined_mask_and_the_nearest_matching_witness() {
    let policy = SharedPolicy::new(
        &[
            vec![
                selector("process", "launcher.exe", "name", true),
                selector("process", "client.exe", "name", false),
            ],
            vec![selector("process", "C:\\apps", "folder", false)],
            vec![selector("service", "Dnscache", "name", false)],
        ],
        &(0..8).map(|mask| format!("{mask:x}")).collect::<Vec<_>>(),
    )
    .unwrap();
    let lineage = [client(), Identity::new("launcher.exe", None, Some(""))];
    let mut witnesses = Vec::new();
    let first = policy
        .classify(&lineage, Some("dnscache"), &mut witnesses)
        .unwrap();
    assert_eq!(&*first, "7");
    assert_eq!(witnesses, [(0, 0), (1, 0), (2, 0)]);
    assert!(Arc::ptr_eq(
        &first,
        &policy
            .classify(&lineage, Some("DNSCACHE"), &mut Vec::new())
            .unwrap()
    ));
    assert_eq!(
        &*policy.classify(&lineage, None, &mut Vec::new()).unwrap(),
        "3"
    );
    assert!(policy.needs_path("client.exe", false));
}

#[test]
fn package_ancestry_folder_boundaries_and_service_names_are_exact() {
    let mut witnesses = Vec::new();
    let package = policy(vec![selector("package", "App_family", "name", true)]);
    let parent = Identity::new("launcher.exe", None, Some("App_family"));
    assert_eq!(
        &*package
            .classify(&[client(), parent], None, &mut witnesses)
            .unwrap(),
        "1"
    );
    assert_eq!(witnesses, [(0, 1)]);
    assert_eq!(
        &*package
            .classify(&[client()], None, &mut Vec::new())
            .unwrap(),
        "0"
    );
    let folder = policy(vec![selector("process", "C:\\apps", "folder", true)]);
    assert_eq!(
        &*folder.classify(&[client()], None, &mut Vec::new()).unwrap(),
        "1"
    );
    let other = Identity::new("client.exe", Some("C:/apps-other/client.exe"), Some(""));
    assert_eq!(
        &*folder.classify(&[other], None, &mut Vec::new()).unwrap(),
        "0"
    );
    let service = policy(vec![selector("service", "Dnscache", "name", false)]);
    assert_eq!(
        &*service
            .classify(&[client()], Some("DNSCache"), &mut Vec::new())
            .unwrap(),
        "1"
    );
    assert_eq!(
        &*service
            .classify(&[client()], Some("BITS"), &mut Vec::new())
            .unwrap(),
        "0"
    );
}

#[test]
fn missing_or_uncompiled_identity_is_an_error_not_fallback() {
    assert!(SharedPolicy::new(&[], &[]).is_err());
    let policy = SharedPolicy::new(
        &[vec![selector("process", "client.exe", "name", false)]],
        &["0".into()],
    )
    .unwrap();
    assert!(policy.classify(&[client()], None, &mut Vec::new()).is_err());
}

#[test]
fn windows_ordinal_matching_handles_unicode_without_expanding_or_using_locale() {
    assert!(text::equal("КЛИЕНТ🌍.exe", "клиент🌍.exe"));
    assert!(text::starts_with(
        "C:/ПРОГРАММЫ/🌍/app.exe",
        "c:/программы/🌍/"
    ));
    assert!(!text::equal("straße.exe", "STRASSE.exe"));
    assert!(text::protected("C:\\app\\XRAY.EXE"));
}
#[test]
fn recycled_parent_does_not_inherit_and_live_ancestry_survives_launcher_exit() {
    let policy = policy(vec![selector("process", "launcher.exe", "name", true)]);
    let mut tree = ProcessTree::new(Some(policy), []);
    let parent = process(10, 100, 0, "launcher.exe");
    let child = process(20, 150, 10, "client.exe");
    tree.update([parent.clone(), child.clone()], 200).unwrap();
    assert_eq!(
        tree.decide(child.key, 0, None).unwrap().kind,
        Kind::Selected
    );
    tree.update(
        [
            ProcessInfo {
                exited: Some(160),
                ..parent.clone()
            },
            process(10, 170, 0, "other.exe"),
        ],
        300,
    )
    .unwrap();
    assert_eq!(
        tree.decide(child.key, 0, None).unwrap().kind,
        Kind::Selected
    );
    // The next native poll confirms the current parent's lifetime through the new child.
    let next_child = process(21, 310, 10, "client.exe");
    tree.update([process(10, 170, 0, "other.exe"), next_child.clone()], 400)
        .unwrap();
    assert_eq!(
        tree.decide(next_child.key, 0, None)
            .unwrap()
            .mask
            .as_deref(),
        Some("0")
    );
    tree.update([], 200_000_000).unwrap();
    assert!(tree.contains(parent.key));
}
#[test]
fn stopped_generation_is_not_resurrected_and_package_identity_is_not_erased() {
    let p = process(10, 100, 0, "client.exe");
    let mut tree = ProcessTree::new(None, []);
    let original = ProcessInfo {
        package: Some("App_family".into()),
        ..p.clone()
    };
    tree.update([original], 1000).unwrap();
    let stopped = ProcessInfo {
        name: String::new(),
        path: None,
        package: None,
        exited: Some(200),
        ..p.clone()
    };
    tree.update([stopped], 1000).unwrap();
    tree.update([p], 1000).unwrap();
    let observed = tree.processes().next().unwrap();
    assert_eq!(observed.exited, Some(200));
    assert_eq!(observed.name, "client.exe");
    assert_eq!(observed.package.as_deref(), Some("App_family"));
}
#[test]
fn uncertain_ancestry_and_package_identity_remain_unresolved() {
    let policy = policy(vec![selector("package", "App_family", "name", false)]);
    let mut tree = ProcessTree::new(Some(policy), []);
    let mut child = process(20, 150, 10, "client.exe");
    child.package = None;
    tree.update([child.clone()], 200).unwrap();
    assert_eq!(
        tree.decide(child.key, 0, None).unwrap().kind,
        Kind::Unresolved
    );
    child.package = Some("".into());
    tree.update([child.clone()], 200).unwrap();
    assert_eq!(
        tree.decide(child.key, 100, None).unwrap().kind,
        Kind::Unresolved
    );
    tree.set_rules(None, [child.key]);
    assert_eq!(
        tree.decide(child.key, 0, None).unwrap().kind,
        Kind::Unselected
    );
}

#[test]
fn native_absence_retires_lost_exits_but_preserves_known_ancestry() {
    let rules = policy(vec![selector("process", "parent", "name", true)]);
    let mut tree = ProcessTree::new(Some(rules), []);
    let parent = process(100, 1000, 0, "parent.exe");
    let child = process(101, 1200, 100, "child.exe");
    let orphan = process(102, 1300, 0, "orphan.exe");
    tree.update([parent.clone(), child.clone(), orphan.clone()], 1500)
        .unwrap();
    tree.reconcile_presence(2000, |key| {
        if key == child.key {
            Presence::Present
        } else {
            Presence::Absent
        }
    });
    // Unknown exit timing is not invented, and a known child's lineage survives.
    assert!(tree
        .processes()
        .find(|p| p.key == parent.key)
        .unwrap()
        .exited
        .is_none());
    tree.update([], 2000 + 110_000_000).unwrap();
    assert!(tree.contains(parent.key));
    assert!(!tree.contains(orphan.key));
    assert_eq!(
        tree.decide(child.key, 900, None).unwrap().kind,
        Kind::Selected
    );
    // A later child cannot inherit from a parent already proven absent.
    let later = process(103, 3000, 100, "later.exe");
    tree.update([later.clone()], 2000 + 110_000_000).unwrap();
    assert_eq!(
        tree.decide(later.key, 900, None).unwrap().kind,
        Kind::Unresolved
    );
}
#[test]
fn absence_does_not_retire_post_snapshot_births_or_a_present_identity() {
    let mut tree = ProcessTree::new(None, []);
    let future = process(100, 3000, 0, "future.exe");
    let present = process(101, 1000, 0, "present.exe");
    tree.update([future.clone(), present.clone()], 4000)
        .unwrap();
    tree.reconcile_presence(2000, |_| Presence::Absent);
    tree.reconcile_presence(2500, |key| {
        if key == present.key {
            Presence::Present
        } else {
            Presence::Absent
        }
    });
    tree.update([], 2000 + 110_000_000).unwrap();
    assert!(tree.contains(future.key));
    assert!(tree.contains(present.key));
}
#[test]
fn repeated_missing_exit_batches_remain_bounded_without_resetting_live_history() {
    let mut tree = ProcessTree::new(None, []);
    let live = process(100, 1, 0, "live.exe");
    tree.update([live.clone()], 2).unwrap();
    for batch in 0..80 {
        let now = 1_000_000_000 * (batch + 1);
        tree.update(
            (0..1000u32).map(|i| process(1000 + i, now + i64::from(i), 0, "short.exe")),
            now,
        )
        .unwrap();
        assert_eq!(tree.processes().count(), 1001);
        tree.reconcile_presence(now + 1000, |key| {
            if key == live.key {
                Presence::Present
            } else {
                Presence::Absent
            }
        });
        tree.update([], now + 110_000_000).unwrap();
        assert_eq!(tree.processes().count(), 1);
    }
    assert!(tree.contains(live.key));
}

#[test]
fn current_snapshot_reconciles_lost_start_with_proven_parent() {
    use wayrill_capture::process_decisions::ProcessDecisions;
    let rules = policy(vec![selector("process", "parent", "name", true)]);
    let mut tree = ProcessTree::new(Some(rules), []);
    let parent = process(100, 1000, 0, "parent.exe");
    let other = process(200, 1000, 0, "other.exe");
    tree.update([parent.clone(), other.clone()], 1500).unwrap();
    // ETW lost these new processes' start events. A complete native snapshot
    // still supplies exact creation generations, parents and package identity.
    let mut child = process(101, 2200, 100, "browser.exe");
    let mut helper = process(102, 2300, 101, "network.exe");
    let mut unrelated = process(201, 2400, 200, "client.exe");
    for info in [&mut child, &mut helper, &mut unrelated] {
        info.saw_start_event = false;
    }
    tree.update(
        [
            parent,
            other,
            child.clone(),
            helper.clone(),
            unrelated.clone(),
        ],
        2500,
    )
    .unwrap();
    let mut decisions = ProcessDecisions::new(&tree, 2000, None);
    assert_eq!(decisions.current(101, None).unwrap().kind, Kind::Selected);
    assert_eq!(decisions.current(102, None).unwrap().kind, Kind::Selected);
    assert_eq!(
        decisions.current(201, None).unwrap().mask.as_deref(),
        Some("0")
    );
    assert_eq!(
        decisions.current(102, None).unwrap().process,
        Some(helper.key)
    );
}

#[test]
fn late_child_cannot_adopt_an_absent_generation_with_unknown_exit() {
    let rules = policy(vec![selector("process", "parent", "name", true)]);
    let mut tree = ProcessTree::new(Some(rules), []);
    let parent = process(100, 1000, 0, "parent.exe");
    tree.update([parent], 1500).unwrap();
    // Its exit was lost. A different generation reused PID 100, launched a
    // child and ended between polls, without leaving its own start event.
    tree.reconcile_presence(2000, |_| Presence::Absent);
    let child = process(101, 1700, 100, "child.exe");
    tree.update([child.clone()], 2100).unwrap();
    assert_eq!(
        tree.decide(child.key, 900, None).unwrap().kind,
        Kind::Unresolved
    );
}

#[test]
fn refreshed_parent_identity_cannot_keep_a_contradictory_cached_edge() {
    let rules = policy(vec![selector("process", "parent", "name", true)]);
    let mut tree = ProcessTree::new(Some(rules), []);
    let mut child = process(101, 1700, 100, "child.exe");
    child.saw_start_event = false;
    tree.update(
        [
            process(100, 1000, 0, "parent.exe"),
            process(200, 1100, 0, "other.exe"),
            child.clone(),
        ],
        1800,
    )
    .unwrap();
    assert_eq!(
        tree.decide(child.key, 900, None).unwrap().kind,
        Kind::Selected
    );
    child.parent_pid = 200;
    tree.update([child.clone()], 2100).unwrap();
    assert_eq!(
        tree.decide(child.key, 900, None).unwrap().mask.as_deref(),
        Some("0")
    );
}

#[test]
fn late_parent_event_cannot_leave_a_browser_on_a_recycled_launchers_route() {
    let rules = policy(vec![selector("process", "codex.exe", "name", true)]);
    let mut tree = ProcessTree::new(Some(rules), []);
    let old_launcher = process(100, 1000, 0, "codex.exe");
    tree.update([old_launcher], 1100).unwrap();

    let mut browser = process(101, 1400, 100, "opera.exe");
    browser.parent_sequence = 72;
    browser.sequence = 73;
    let mut network = process(102, 1500, 101, "opera.exe");
    network.parent_sequence = 73;
    tree.ingest([browser.clone(), network.clone()]);
    tree.refresh(1600).unwrap();
    assert_eq!(
        tree.decide(network.key, 900, None).unwrap().kind,
        Kind::Unresolved
    );

    let mut explorer = process(100, 1300, 0, "explorer.exe");
    explorer.sequence = 72;
    tree.ingest([explorer]);
    tree.refresh(1700).unwrap();
    assert_eq!(
        tree.decide(network.key, 900, None).unwrap().mask.as_deref(),
        Some("0")
    );
}

#[test]
fn a_cold_inventory_cannot_link_opera_to_a_later_use_of_its_parent_pid() {
    let rules = policy(vec![selector("process", "codex.exe", "name", true)]);
    let mut codex = process(100, 1000, 0, "codex.exe");
    let mut opera = process(101, 1400, 100, "opera.exe");
    let mut network = process(102, 1600, 101, "opera.exe");
    for info in [&mut codex, &mut opera, &mut network] {
        info.saw_start_event = false;
    }
    opera.sequence = 72;
    network.sequence = 74;

    // The service restarted with Opera open. Windows reused its exited
    // launcher's PID after an adjustment to the system clock.
    for (sequence, expected) in [(73, "0"), (71, "1")] {
        codex.sequence = sequence;
        let mut tree = ProcessTree::new(Some(rules.clone()), []);
        tree.update([codex.clone(), opera.clone(), network.clone()], 1800)
            .unwrap();
        assert_eq!(
            tree.decide(network.key, 1750, None)
                .unwrap()
                .mask
                .as_deref(),
            Some(expected)
        );
    }
}

#[test]
fn native_poll_does_not_replace_a_browser_parent_from_its_start_event() {
    let rules = policy(vec![selector("process", "codex.exe", "name", true)]);
    let mut tree = ProcessTree::new(Some(rules), []);
    let launcher = process(100, 1000, 0, "codex.exe");
    let mut explorer = process(200, 1100, 0, "explorer.exe");
    explorer.sequence = 72;
    let mut browser = process(101, 1400, 200, "opera.exe");
    browser.parent_sequence = 72;
    tree.update([launcher, explorer, browser.clone()], 1500)
        .unwrap();
    assert_eq!(
        tree.decide(browser.key, 900, None).unwrap().mask.as_deref(),
        Some("0")
    );

    let snapshot = ProcessInfo {
        parent_pid: 100,
        parent_sequence: 0,
        saw_start_event: false,
        ..browser.clone()
    };
    tree.update([snapshot], 1600).unwrap();
    assert_eq!(
        tree.decide(browser.key, 900, None).unwrap().mask.as_deref(),
        Some("0")
    );
}

#[test]
fn a_retired_pid_cannot_shadow_a_live_owner_after_a_clock_correction() {
    use wayrill_capture::process_decisions::ProcessDecisions;
    let rules = policy(vec![selector("process", "browser", "name", false)]);
    let mut tree = ProcessTree::new(Some(rules), []);
    let mut old = process(100, 3000, 0, "peer.exe");
    old.exited = Some(3100);
    let live = process(100, 2000, 0, "browser.exe");
    tree.update([old, live.clone()], 2500).unwrap();
    let mut decisions = ProcessDecisions::new(&tree, 0, None);
    let decision = decisions.current(100, None).unwrap();
    assert_eq!(decision.kind, Kind::Selected);
    assert_eq!(decision.process, Some(live.key));
}

#[test]
fn stale_selected_service_host_waits_for_a_fresh_catalog_after_pid_reuse() {
    use wayrill_capture::{
        process_decisions::ProcessDecisions,
        services::{ServiceInfo, ServiceSnapshot},
    };
    let rules = policy(vec![selector("service", "DnsClient", "name", false)]);
    let mut tree = ProcessTree::new(Some(rules), []);
    let mut host = process(100, 1000, 0, "host.exe");
    tree.update([host.clone()], 1100).unwrap();
    let catalog = ServiceSnapshot::new(
        &[ServiceInfo {
            name: "DnsClient".into(),
            display_name: String::new(),
            pid: 100,
        }],
        tree.processes(),
        &["DnsClient".into()],
    );
    host.exited = Some(1200);
    let replacement = process(100, 1300, 0, "ordinary.exe");
    tree.update([host, replacement.clone()], 1400).unwrap();
    let mut decisions = ProcessDecisions::new(&tree, 900, Some(&catalog));
    let pending = decisions.current(100, None).unwrap();
    assert_eq!(pending.kind, Kind::Unresolved);
    assert!(pending.service_pending);
    assert_eq!(pending.process, Some(replacement.key));
    let fresh = ServiceSnapshot::new(&[], tree.processes(), &["DnsClient".into()]);
    let mut decisions = ProcessDecisions::new(&tree, 900, Some(&fresh));
    assert_eq!(
        decisions.current(100, None).unwrap().mask.as_deref(),
        Some("0")
    );
}

#[test]
fn native_absence_blocks_current_ownership_without_erasing_child_history() {
    use wayrill_capture::process_decisions::ProcessDecisions;
    let rules = policy(vec![selector("process", "parent", "name", true)]);
    let mut tree = ProcessTree::new(Some(rules), []);
    let parent = process(100, 1000, 0, "parent.exe");
    let child = process(101, 1200, 100, "child.exe");
    tree.update([parent.clone(), child.clone()], 1500).unwrap();
    tree.reconcile_presence(2000, |key| {
        if key == child.key {
            Presence::Present
        } else {
            Presence::Absent
        }
    });
    tree.refresh(2100).unwrap();
    let mut decisions = ProcessDecisions::new(&tree, 900, None);
    assert_eq!(decisions.current(100, None).unwrap().kind, Kind::Unresolved);
    assert_eq!(decisions.current(101, None).unwrap().kind, Kind::Selected);
}

#[test]
fn presence_is_applied_to_new_etw_nodes_before_building_parent_edges() {
    let rules = policy(vec![selector("process", "parent", "name", true)]);
    let mut tree = ProcessTree::new(Some(rules), []);
    let parent = process(100, 1000, 0, "parent.exe");
    let mut child = process(101, 1200, 100, "child.exe");
    tree.ingest([parent.clone(), child.clone()]);
    tree.reconcile_presence(2000, |key| {
        if key == child.key {
            Presence::Present
        } else {
            Presence::Absent
        }
    });
    tree.refresh(2100).unwrap();
    assert_eq!(
        tree.decide(child.key, 900, None).unwrap().kind,
        Kind::Unresolved
    );
    // A real parent sequence, unlike the PID alone, identifies that generation.
    let mut parent = parent;
    parent.sequence = 71;
    child.parent_sequence = 71;
    tree.update([parent, child.clone()], 2200).unwrap();
    assert_eq!(
        tree.decide(child.key, 900, None).unwrap().kind,
        Kind::Selected
    );
}
