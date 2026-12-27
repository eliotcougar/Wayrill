# Custom Xray change inventory

Run `npm run xray:inventory` for the upstream commit, registered patches, affected upstream
paths and copied Go files. The [build](../../tools/Build-XrayCores.ps1) defines
application order. The [pins](../../service/dependencies.json) and
[TUN manifest](../../service/daemon/src/tun-core-manifest.json) identify the
binaries. See [upgrading](xray-integration.md) for review steps.

## Active changes

Shared changes apply to both variants. Worker means the TUN-capable variant.
PR references record provenance at the time of review. They do not establish
that a fix has landed in the bundled base.

| ID | Change | Scope | Upstream relationship |
| --- | --- | --- | --- |
| X01 | Configurable UDP listener buffers | Shared | Uses existing public listener-controller hook. App-owned initializer |
| X02 | Independent DNS waiter deadlines and query ownership | Shared | Related focused PR [#7244](https://github.com/XTLS/Xray-core/pull/7244) is closed, unmerged |
| X03 | Cancellable native DNS lookup entrypoint | Shared | Private optional implementation method. Stable `dns.Client` remains unchanged |
| X04 | Shared FakeDNS mapping transport and remote engine | Shared | Private authenticated implementation. General proposal [#7272](https://github.com/XTLS/Xray-core/pull/7272) is closed, unmerged |
| X05 | Request-aware native FakeDNS calls | Shared | Private optional capability/call sites. Associated with X04 |
| X06 | Native resolver for FakeDNS echo requests | Shared | Private protocol and server scheme. Not an upstream DNS protocol |
| X07 | FakeDNS allocator correctness and safe inspection | Shared | Private address-width, publication and locking corrections |
| X08 | Exact FakeDNS occupancy telemetry | Shared | Independent proposal [#7271](https://github.com/XTLS/Xray-core/pull/7271) is closed, unmerged |
| X09 | TUN process, shared-IPv6 and Windows NAT attribution | Worker | Private Windows integration with Wayrill's separate Rust attribution worker |
| X10 | Reopen TUN without reapplying owned Windows settings | Worker | Private service-authorized reuse flag and native setup bypass |
| X11 | Real, upstream-bound ICMP echo through TUN | Worker | Private Windows implementation and packet-stack hooks |
| X12 | Routing-control and FakeDNS authority commands | Worker | App-owned commands. Routing updates use existing upstream gRPC |
| X13 | [Routing decisions](../../service/xray-patches/routing-decisions.patch) | Shared | Sends selected routes and implicit defaults to the service over a bounded, one-way pipe. The worker identifies shared clients and supplies process evidence. |
| X14 | uTLS handshake deadline | Shared | Uses the implementation from unmerged [#7427](https://github.com/XTLS/Xray-core/pull/7427) |
| X15 | Per-destination UDP routing with route-scoped FullCone | Worker | Adapts [#7346](https://github.com/XTLS/Xray-core/pull/7346) to the attributed Wayrill dispatcher |
| X16 | DNS resolver attempt counters | Shared | Uses the existing stats manager and metrics handler. The query counter is a private hook. |
| X17 | XUDP resumption boundaries and large Direct UDP replies | Shared | Source-pinned fixes for the XUDP server and Freedom packet reader |
| X18 | Direct IPv6 route availability on Windows | Shared | Checks the native route at Direct egress and resumes after route recovery |
| X19 | Recovery after a Windows TUN read failure | Worker | Connects unexpected reader termination to Wayrill's existing worker supervision |
| X20 | Host and ICS packet transport and adapter helpers | Worker | One restricted routing instance, with Wintun ownership isolated in a separate job |
| X21 | TCP dial lifetime | Worker | Stop abandoned dispatches and avoid redialing the same literal Direct peer |

Each pipe belongs to one core generation. Version 1 carries the selected outbound,
destination and rule tag. An empty rule denotes the implicit default. A decision
records the dispatch, not whether the remote peer answered. A slow reader can
lose observations, and the next record reports the number missed. Routing never
waits for the reader. Application proof stays out of ordinary logs.

### IP retries in chained filters

With `IPIfNonMatch`, taking a child's unmatched output can permit a lookup
within that branch. It must never reopen a different branch selected by the
parent. A lookup failure keeps the first pass decision. Adding an explicit
fallback just to observe a connection could suppress this retry. See the
[path projection](../../src/graph/routingTrace.ts), [fallback patch](../../service/xray-patches/routing-fallback.patch)
and [runtime instrumentation](../../service/daemon/src/routing_log.rs).

### X02–X08 — DNS lifetimes

A shared query must outlive any one waiter, but a query with no waiters should
release its resources. A successful family remains usable when the other times
out. Keep pool occupancy separate from access to individual mappings. Revealing
the count does not require exposing domains or changing eviction order.
See the [DNS patch](../../service/xray-patches/shared-fakedns.patch).

### X15 — UDP ownership

A single socket can reach peers that require different routes. Reusing its
verified owner cannot justify reusing its first destination's routing decision.
Expiring a destination alias must not close a socket still used by another peer.
Exercise both ordinary and shared traffic after any change to the
[dispatcher](../../service/xray-patches/tun-udp-routes.patch).

### X20 — TUN and the adapter boundary

The router needs credentials, the adapter helper needs Windows privileges,
and the keeper must survive replacement of the router. Keep those lifetimes
independent. Retiring an adapter is different from unexpectedly losing its
reader. Test a genuine read failure alongside ordinary shutdown to catch
recovery loops.

### X21 — TUN TCP lifetime

The OS already retries a SYN. Repeating a literal Direct dial can retain
thousands of abandoned peers. A reset can release a pending dispatch, but
a FIN still permits a reply. Domain resolution and dialer proxies can offer
meaningful alternative attempts.

## Merged, removed and unshipped work

| Work | Current disposition |
| --- | --- |
| UDP dialer controllers receiving the remote destination | [#7201](https://github.com/XTLS/Xray-core/pull/7201) merged. Included in the pinned base. No separate active backport. Regression remains in X01's test file. |
| Early SOCKS UDP association timer initialization | Fangliding's [#7203](https://github.com/XTLS/Xray-core/pull/7203) merged. Included in the pinned base. Older local cleanup/timer workarounds and backport removed. Regression retained. |
| Windows single-family interface binding | [#7214](https://github.com/XTLS/Xray-core/pull/7214) merged and included in v26.10.29. Both cores use upstream's family-restricted retry and TUN binding implementation, without a local backport. The build runs upstream's UDP binding regression. |
| Live outbound replacement engine / `ReplaceOutbounds` / `AlterOutbound` wrapper | Removed from the packaged cores. Outbound changes use the service's guarded core restart. Do not treat old proposal branches or reports as shipped functionality. |
| Dedicated UDP sockopts proposal | Not shipped as a new Xray configuration API. Current listener behavior is X01 using the existing hook. |
| gVisor-era TUN/ICMP integration | Retired. The pinned core uses the lightweight stack. The builder rejects gVisor packages in the Windows runtime dependency graph. An indirect module used by upstream tests is not evidence that it is linked into the executable. |
| Separate app-owned Go extension module | Migration **shelved**. The current build layout remains authoritative. See [integration notes](xray-integration.md). |
