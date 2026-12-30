# Before relying on Wayrill

Wayrill runs on **Windows 10 and 11 x64**. The [stable installer](https://github.com/eliotcougar/Wayrill/releases/latest) includes the desktop, service, matched Xray builds, browser integration files, Aquifer, Pool and original XTLS geodata. You supply the server credentials or subscription. WinSCP for Aquifer is a separate install.

**Wayrill Pool is a preview and is not ready for production use.** Use test accounts while evaluating publication, permissions and automatic updates. Treat invitation codes and backups as credentials.

## Check a setup before leaving it unattended

1. [Back up](guide/backups.md) a working configuration. Keep an independent path to a remote PC.
2. Start routing. Test a new connection that should go Direct and one that should use a proxy. Inspect the matched rule and compare the exit IP with the expected server.
3. If you share a connection, repeat the check from a client device. If you depend on app rules, launch the actual app and check which process matched.
4. Test the transitions that matter to you, including sleep, an uplink change and a reboot. Verify that **Stop** restores the expected Windows settings. [Startup and close behavior](guide/getting-started.md#understand-apply-stop-and-close) explains what happens at the next sign-in.

The installer is unsigned. A checksum can confirm that the bytes match a release. It does not establish a publisher identity. Review the [upgrade notes](guide/upgrades.md) before migrating older graphs.

## Boundaries

| Area | What to expect |
| --- | --- |
| Platforms | Windows x64 desktop/service. Linux, macOS, ARM64 and mobile builds are not supplied. |
| Shared connection | Uses Windows ICS and an accepted native adapter pair. Destination-based routing is supported; per-client IP/MAC selection is unavailable. |
| Shared IPv6 | Requires host TUN and the documented private-link/client prerequisites. It is not general DHCPv6, delegated-prefix or NAT66 support. |
| Other VPNs and uplinks | Explicitly selected interfaces stay deliberate; they are not silently replaced by unrelated adapters. Validate coexistence on your own setup. |
| App protection | Covers selected apps on host TUN routes. Split routes stay available during unexpected adapter failures. Planned restarts and upgrades temporarily block all non-loopback traffic for those apps. Explicit Stop releases protection. |
| Loopback and ICMP | Loopback remains local, subject to explicit Block rules. TUN ICMP echo uses the direct upstream, not the selected proxy. |
| Xray import/export | Preserves supported native values/behavior; original comments, formatting and graph topology are not reconstructed. |

Use [Windows capture](guide/capture.md) and [Internet sharing](guide/sharing.md)
for the required setup and restoration behavior. Test a route with a new
connection. Existing sessions and Windows Internet indicators can be misleading.

Wayrill uses custom Xray executables for Windows integration and FakeDNS diagnostics.
The [customization inventory](development/xray-customizations.md), pinned build
inputs and corresponding source describe those changes. Component licensing is
listed in [third-party notices](https://github.com/eliotcougar/Wayrill/blob/main/THIRD_PARTY_NOTICES.md).

## Reporting a problem

Reports are especially helpful for sleep/reboot/uplink recovery, other VPNs,
sharing transitions, large subscriptions and confusing configuration steps.
Describe the intended route, the actual behavior and whether it is visible in
the filter's Traffic log. Include versions, failure time and sanitized logs.
See [Troubleshooting](guide/troubleshooting.md).

Routing continues with the editor closed. To deliberately end a run, use Stop.
If Start at boot before sign-in is enabled, the next Windows boot starts a new
run from the applied configuration. See [Getting started](guide/getting-started.md)
for the distinction between editing, applying, stopping and closing.
