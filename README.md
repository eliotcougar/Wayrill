<p align="center"><img src="public/brand/wayrill-mark.svg" width="96" alt="Wayrill"></p>

# Wayrill

**Wayrill is a visual Xray-core client for Windows 10 and 11 x64.** Build traffic
and DNS rules on a graph and see which routes your apps use. We vibe-coded the
entire app, apart from Xray-core and third-party dependencies, with **OpenAI Codex**,
most recently using **GPT-6.2 Sol** and **GPT-6.3 Astra**.

[**Download Wayrill 0.43.10 for Windows x64**](https://github.com/eliotcougar/Wayrill/releases/download/v0.43.10/Wayrill_0.43.10_x64-setup.exe) ·
[Release notes](https://github.com/eliotcougar/Wayrill/releases/tag/v0.43.10) ·
[Getting started](docs/guide/getting-started.md) ·
[Handbook](docs/README.md) ·
[Report a problem](https://github.com/eliotcougar/Wayrill/issues)

[![Checks](https://github.com/eliotcougar/Wayrill/actions/workflows/checks.yml/badge.svg?branch=main)](https://github.com/eliotcougar/Wayrill/actions/workflows/checks.yml)
[![CodeQL](https://github.com/eliotcougar/Wayrill/actions/workflows/codeql.yml/badge.svg?branch=main)](https://github.com/eliotcougar/Wayrill/actions/workflows/codeql.yml)

![Wayrill 0.43.10 graph showing separate filters for shared devices, LAN clients and local apps, with active proxy and DNS routes highlighted](docs/images/wayrill.png)

## What sets Wayrill apart

### Routing and Windows integration

- **[Visual routing graph](docs/guide/graphs.md)** — Chain filters through named outputs. Choose the DNS resolver, the route to that resolver and the route to the site independently.
- **[Live route switching](docs/guide/graphs.md#drafts-stash-and-immediate-actions)** — Swap a server, group or chain without reconnecting nodes or applying unrelated edits. Switch the **Main** route from the tray.
- **[Windows app rules](docs/guide/traffic-rules.md#match-applications)** — Match host TUN traffic by executable name, path, folder, Windows service or app package. Include child processes when an app delegates networking. Ambiguous ownership defaults to Block.
- **[Internet Connection Sharing](docs/guide/sharing.md)** — Give shared devices a separate ICS TUN path with its own rules. Check the gateway, DHCP and DNS, and repair sharing from the editor.
- **[Traffic priority](docs/guide/capture.md#traffic-priority)** — Prioritize apps, destination ports or shared devices during bursts of new connections. Set optional upload and download limits across both TUN adapters.
- **[App protection](docs/guide/capture.md#loopback-permissions-and-app-protection)** — Keep selected apps from bypassing a failed TUN while preserving intentional Direct and split routes. Planned restarts and upgrades temporarily block their non-loopback traffic. **Stop** releases protection.
- **[Reusable filters](docs/guide/traffic-rules.md#reuse-and-update-rule-sources)** — Refresh traffic and DNS rules from files or URLs while retaining local additions. Map imported v2rayN rules to named outputs.
- **[UDP and BitTorrent routing](docs/guide/traffic-rules.md#match-bittorrent-peers)** — Route each new UDP destination independently, even on a shared socket. Distinguish µTP peers from DHT traffic at the same endpoint. Encrypted TCP peer detection is best effort.
- **[Per-app timezones](docs/guide/timezones.md)** — Give a supported 32-bit or 64-bit app a manual timezone or one based on a chosen exit IP. Windows keeps its own timezone.

### Live traffic and diagnostics

- **[Traffic glow](docs/guide/graphs.md)** — Highlight new connections, throughput or both. Hover over a link to see upload and download rates. Merged links show the sum of their branches. Purple links show DNS activity.
- **[Traffic log](docs/guide/traffic-rules.md#inspect-the-traffic-log)** — Trace a connection to the matched rule, output and server selected by a policy group. See which process or ancestor matched an app rule.
- **[Routing playground](docs/guide/testing-statistics.md#explain-a-route-or-test-dns)** — Simulate a connection against the draft or active graph. Supply an app, its parent processes and a destination to find the first matching rule.
- **[Test this domain](docs/guide/testing-statistics.md#explain-a-route-or-test-dns)** — Run a real DNS query through unsaved settings and inspect answers, TTLs and fallback attempts without restarting routing.
- **[Connection diagnostics](docs/guide/capture.md#traffic-priority)** — Compare queue delays, app lookup times and TCP setup by priority. Check [response times, failures and cache hits](docs/guide/dns.md#compare-dns-servers) per resolver. Reset each set of counters independently.

### Included tools

- **[Browser Companion](docs/guide/browser-companion.md)** — Inspect the current tab’s domains and recent matching routes in Chromium browsers or Firefox. Open a rule draft from the popup to add a domain or GeoSite group. The bundled Firefox extension is Mozilla-signed.
- **[Wayrill Aquifer](docs/guide/aquifer.md)** — Manage Linux Xray servers over SSH. Import WinSCP or PuTTY sessions, trace Nginx routes to local inbounds, generate client profiles and validate changes before deployment. Requires WinSCP. Nginx routes are read-only.
- **[Private port forwarding](docs/guide/private-forwarding.md)** — Reach TCP services on several PCs behind NAT through one Xray relay and one viewer profile. Each service gets its own local port.
- **[Wayrill Pool](docs/guide/pool.md) — Preview, not ready for production use.** Assign graphs, server credentials, filters and app rules per user. Publish to a folder or serve over HTTPS. Test an invitation without starting routing. Subscribers can keep local capture settings and personal rules across updates.

## Standard Xray client features

| Feature | Supported options |
| --- | --- |
| [Traffic capture](docs/guide/capture.md) | IPv4 and IPv6 TUN, HTTP, SOCKS, mixed and fixed-destination listeners. Windows proxy settings, WinHTTP, proxy environment variables and AppContainer loopback exemptions. |
| [Protocols](docs/reference/protocols.md) | VLESS, VMess, Trojan, Shadowsocks, WireGuard, Hysteria 2, MASQUE, SOCKS and HTTP CONNECT. Direct, Block, Loopback and DNS outbounds. |
| [Transports and security](docs/reference/protocols.md) | RAW/TCP, WebSocket, HTTP Upgrade, gRPC, XHTTP, mKCP, XDrive, TLS and REALITY on compatible profiles. |
| [Traffic rules](docs/guide/traffic-rules.md) | Domains, IP ranges, GeoSite, GeoIP, ports, TCP/UDP and detected protocols. AND/OR conditions, ordered rules and an explicit fallback. |
| [DNS](docs/guide/dns.md) | Split DNS, resolver groups, DNS over HTTPS, static hosts, caching, fallback, answer filtering and FakeDNS. |
| [Stash and subscriptions](docs/guide/stash.md) | Share links, plain and Base64 lists, SIP008 and configuration files. Per-subscription refresh schedules, locked entries and favorites. |
| [Policy groups and chains](docs/guide/stash.md) | Observatory health checks, lowest latency, least load, random and round-robin selection, fallback servers and multi-hop proxy chains. |
| [Tests and monitoring](docs/guide/testing-statistics.md) | Delay, UDP reachability, download speed and exit IP tests. Live rates and totals per source and outbound, plus overall rate history. |
| [Resource files](docs/guide/resources-defaults.md) | Browse GeoSite and GeoIP groups, choose defaults and schedule updates. Bundled XTLS data and optional Russian, Iranian and Chinese lists. |
| [Configuration](docs/guide/backups.md) | [Xray JSON import and export](docs/reference/xray-import.md), shared defaults, per-node overrides and optionally encrypted backups of the full setup, a graph, Stash or a filter. |
| [Background operation](docs/guide/getting-started.md#understand-apply-stop-and-close) | Windows service, optional routing before sign-in, automatic recovery and [in-app updates](docs/guide/upgrades.md). |

## First connection

The installer is unsigned and requires administrator approval. You supply the
server or subscription. [Back up](docs/guide/backups.md) before upgrading.
Routing pauses during setup.

1. Open **Stash → Import / add subscription**. Import a server link or subscription URL and test the server.
2. On the default **Local proxy → Direct** graph, right-click **Direct** and choose **Replace → Select from Stash…**. Select your server and click **Replace**.
3. Click **Check**, then **Validate**. Close the results and click **Start**.
4. Set one app’s HTTP or SOCKS5 proxy to `127.0.0.1:10808`. Open a new connection and check **View → Traffic statistics**.

Closing the editor leaves routing active. Use **Stop** to end it.

[Capture the whole PC](docs/guide/capture.md) · [Join a Pool](docs/guide/join-pool.md) · [Example graphs](docs/guide/examples.md) · [Troubleshooting](docs/guide/troubleshooting.md) · [Limitations](docs/BETA.md)

## Development and licensing

[Build on Windows](docs/development/building.md) · [Architecture](docs/development/architecture.md) · [Xray modifications](docs/development/xray-customizations.md) · [Contribute](CONTRIBUTING.md) · [Report a security issue privately](SECURITY.md)

The app and coordinator use the [MIT license](LICENSE), the [attribution worker](service/capture/LICENSE) uses GPL-3.0-only, and Xray-derived code uses MPL-2.0. See [third-party notices](THIRD_PARTY_NOTICES.md).

Built on [Xray-core](https://github.com/XTLS/Xray-core), [Tauri](https://tauri.app), [React Flow](https://reactflow.dev) and [libavoid-js](https://github.com/Aksem/libavoid-js), with inspiration from [v2rayN](https://github.com/2dust/v2rayN) and [v2rayNG](https://github.com/2dust/v2rayNG).
