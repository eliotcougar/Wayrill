# Choosing an Xray control mechanism

This decision table comes from a [historical upstream audit](xray-control-inventory.json)
of **v26.10.21**. Use `npm run xray:inventory` for the current build. Verify the
registration and behavior of a hook in that build before relying on it. A
protobuf declaration alone cannot establish whether the executable wires up
a producer.

| Need | Official mechanism | Available to an external stock process? | Important boundary |
| --- | --- | --- | --- |
| Replace/append traffic rules and balancers | `RoutingService.AddRule` | Yes, if enabled at startup | Does not replace DNS, router domain strategy or the Lua engine. Existing flows keep their handlers |
| Add/remove listeners or outbound handlers | `HandlerService` | Yes | Separate calls, no cross-operation transaction or general replacement RPC |
| Change inbound users | `AlterInbound` user operations | Yes, for implementations with `UserManager` | Not a general inbound settings update |
| Select a policy-group target temporarily | `OverrideBalancerTarget` | Yes | App must validate target. Runtime choice is not persisted |
| Ask which outbound a synthetic request would use | `TestRoute` | Yes | May resolve DNS, advance balancing state and fire webhooks. Not a connectivity test |
| Collect counters and health observations | `StatsService`, `ObservatoryService`, HTTP metrics | Yes | Polling snapshots. Not exact wall-clock rates or complete connection history |
| Inspect CPU/heap/goroutines | HTTP metrics' pprof endpoints | Yes | Diagnostic work with overhead. No built-in authentication |
| Receive rule events | Rule HTTP webhook | Yes, with rule configuration | Asynchronous, per-event HTTP. Not a lossless ordered journal |
| Subscribe to route decisions over gRPC | `SubscribeRoutingStats` | **Declared but unwired in standard registration** | A custom Go integration must supply both a channel and event producer |
| Set default socket buffers/protection/binding | Listener/dialer controllers | **Go embedding executable required** | Process-global, setup-time hooks. Not a setting in the unchanged `xray.exe` |
| Replace the system dialer | `UseAlternativeSystemDialer` | Go embedding executable required | Substantial responsibility for routing, UDP semantics, context and socket options |
| Generate traffic through the core without a proxy listener | `core.Dial`, `core.DialUDP`, dispatcher interfaces | Go embedding required | UDP helper is beta and has implementation limits |
| Execute custom routing/DNS decisions | Lua hooks | Yes, through configured local scripts | Restricted execution at specific hooks, not a general management API |
| Update resource matchers without restarting | Scheduled geodata reload. In-process registries | Scheduled mode: yes. Immediate registry calls: Go integration | No stock reload-now RPC. Not a single atomic transaction across all matcher classes |
| Refresh file-backed TLS certificates | Built-in certificate reload/OCSP timer | Yes | Limited to certificate behavior, not a generic listener reload |
| Manage ICS, Windows proxy, WinHTTP, environment scopes, adapters, ownership or recovery | Wayrill service | No Xray facility | Remains an elevated Windows lifecycle responsibility |

Live operations affect different parts of a running system. An existing flow
can keep an earlier handler after a rule change. Separate handler calls do
not provide a transaction across routing, DNS and Windows settings. For a
change spanning several owners, use the [service transaction](lifecycle.md).

A Go hook still needs code linked into a custom binary. Compare that cost with
the [existing changes](xray-customizations.md) before adding another extension.
