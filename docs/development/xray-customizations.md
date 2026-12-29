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
| X16 | [Resolver statistics](../../service/xray-patches/resolver-activity.patch) | Shared | Xray reports per-entry attempts for graph activity, cache hits, timed replies and failures through the existing metrics handler. The service resets selected entries at the next fresh sample without changing activity deltas. |
| X17 | XUDP resumption boundaries and large Direct UDP replies | Shared | Source-pinned fixes for the XUDP server and Freedom packet reader |
| X18 | Direct IPv6 route availability on Windows | Shared | Checks the native route at Direct egress and resumes after route recovery |
| X19 | Recovery after a Windows TUN read failure | Worker | Connects unexpected reader termination to Wayrill's existing worker supervision |
| X20 | Host and ICS packet transport and adapter helpers | Worker | One restricted routing instance, with Wintun ownership isolated in a separate job |
| X21 | TCP dial lifetime | Worker | Stop abandoned dispatches and avoid redialing the same literal Direct peer |
| X22 | TUN traffic priority | Worker | [Bounded admission](../../service/tun-core/wayrill_priority_windows.go) for host and shared connections, with [queue counters](../../service/xray-patches/tun-priority.patch) |
| X23 | [Windows interface lookup](../../service/xray-patches/windows-interface.patch) | Shared | Resolve the selected adapter by its exact name for socket binding and Direct IPv6 route checks. Avoid enumerating every adapter per connection or caching a reusable interface index. |
| X24 | [BitTorrent peer classification](../../service/tun-core/wayrill_bittorrent_windows.go) | Worker | Separate µTP streams from [DHT queries](../../service/tun-core/wayrill_dht_windows.go) on a shared socket during routing and queue trimming. The [TCP fallback](../../service/xray-patches/tun-bittorrent.patch) requires a recent µTP SYN or peer query, the same process generation and endpoint, and a compatible encrypted opening. |
| X25 | [Routing DNS dependencies](../../service/xray-patches/tun-routing-dns.patch) | Worker | Check the source, local address and domain before resolving a rule's target IP. On a cache miss, skip a loopback resolver for its own route-only connection only when the [attribution helper](../../service/capture/src/native/owners.rs) confirms the listener PID and process start time. |
| X26 | [TCP setup observations](../../service/xray-patches/tun-tcp-timing.patch) | Worker | Attribute setup delays to the original TUN priority class without changing dispatch, DNS or dial decisions. |
| X27 | [Per-route payload counters](../../service/xray-patches/route-traffic.patch) | Shared | Count bytes after route selection for Xray and TUN. Export active rule totals through the existing metrics endpoint. |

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

For route-only sniffing, the captured IP and the addresses returned for the
sniffed name can select different rules. Keep the configured resolver order
and use the captured IP on lookup failure. A resolver waiting for its own
connection cannot answer a recursive query. Even joining an in-flight lookup
can create that cycle. Uncertain ownership leaves normal DNS behavior intact.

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

On Windows, a Direct socket waits for readability before borrowing a 64 KiB
receive buffer. Go's UDP poller peeks without consuming the datagram. This
matters when redirects require a separate socket per destination. Keep the
full-size read and the single-reader invariant, including after a rejected
reply. A short receive buffer would lose the rest of a large datagram.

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

### X22 — TUN traffic priority

With priority enabled, the TUN worker batches TCP ownership checks by
destination-port priority. Each authenticated result is tied to one full
socket tuple. The helper coalesces requests and indexes the requested local
ports, keeping TCP listeners and wildcard UDP binds. Each scan reuses the
native buffer and reads fresh Windows tables. Skipped ports cannot prove
absence for NAT or socket cleanup. Within a batch, sockets from one PID can
share the process start-time check after the scan. Each socket still uses its
own policy decision. A later observation checks the process again.

First observations and retries have separate capacity. After verification,
both adapters share bounded setup queues. TCP and UDP use separate queues so
TCP bursts cannot age UDP ownership proofs. Application matches override port
hints. Shared devices use the ICS setting.

Under contention, reserved slots let higher classes start promptly. Common
slots rotate between High, Normal and Background with weights of 4, 2 and 1.
For Normal and High traffic a TCP reply, UDP route decision, cancellation or
200 ms timeout releases capacity. Background starts consume one of 12 common
slots for an initial 50 ms on TCP or 24 ms on UDP. Each protocol adjusts
subsequent holds based on lookup delays, failures and interactive waits.
Even instant failures cannot release a full burst at once.

The start rate alone cannot bound outstanding Windows connects. The worker
tracks up to 512 pending Background TCP dials across both adapters. At capacity,
the next dial cancels the oldest pending attempt. Queueing behind unreachable
peers would starve reachable ones for the full Windows timeout. Only the system
dial uses the cancellable context. A successful connect leaves the list before
the stream is handed to its caller.

During bursts of Background TCP starts, [the port guard](../../service/tun-core/wayrill_ports_windows.go)
samples Windows TCP tables off the routing path at most once every two seconds.
It counts distinct local ports in the default dynamic range, including sockets
in TIME_WAIT. This estimates pressure even when connections close quickly.
It cannot determine the exact free port count on machines with custom ranges.
At half occupancy the pending limit gradually falls to 128. At three quarters
the worker also admits at most 16 new Background TCP starts per second.
Samples expire after five seconds and idle workers never poll.

For each direction with a configured ceiling, [the pacer](../../service/tun-core/wayrill_bandwidth_windows.go)
grants payload bytes across both adapters. Its [fair queue](../../service/tun-core/wayrill_bandwidth_queue_windows.go)
tracks service by class, local or shared source, and flow. Waiting callers retain
their buffers and cancel through their dispatch contexts. TCP backpressure
stays in the existing stream. On slow links, turns can be smaller than a
pool buffer. Without a ceiling there is no pacing timer or payload wait.

UDP classifies the actual peer port and rechecks ownership after waiting.
A verified local socket can renew an expired proof before sending a queued
datagram. A mixed-priority socket schedules separate FIFOs under one packet
and memory budget. At capacity a higher class can displace a lower class's
last arrival while leaving at least one packet in each occupied queue.
Under sustained delay, early drops apply only to trains of datagrams bound
for the same peer.

During bursts, [socket cleanup](../../service/tun-core/wayrill_udp_cleanup_windows.go)
asks the attribution helper which idle local endpoints have disappeared.
It can only retire the same association that was checked. Shared cones,
ICS, NAT, unresolved owners and failed observations keep their normal expiry.
Cleanup limits how many dispatches can be closing at once because each
slow Windows socket close can block a worker thread.

Compare the service's `traffic.connectionPressure` samples within one core
generation and measurement period (`sinceMs`). The host and sharing rows report
queued bytes, pending work, attribution times, queue waits and drops. Wait
times are cumulative microseconds.
The service converts disjoint session histogram buckets into p95 and p99
millisecond bounds before sending the snapshot to the desktop.
Shared IPv6 uses the host adapter's counters and the shared priority setting.

The [TCP timers](../../service/tun-core/wayrill_timing_windows.go) measure
completed operations. Application lookup and local setup cover admitted
connections. A chain may make several route decisions or dial attempts, and
a multiplexed stream may need no new socket. DNS is timed inside route
selection. Time to first reply starts before attribution and stops on the
first nonempty write to the TUN client, independently of admission expiry.
TCP timers keep a fixed set of disjoint buckets and a duration sum per stage
and priority. The metrics handler reads these together and skips empty buckets,
retaining the last finite bound for overflow. No per-connection history is kept.
The service takes the first fresh sample after `traffic.resetPriority` as a
baseline. It subtracts cumulative counters and buckets before computing
percentiles, leaving live gauges and the traffic history untouched.

### X24 — BitTorrent upstream plan

The goal is to route peer transfers independently of DHT, trackers and web
seeds. Earlier proposals [#6668](https://github.com/XTLS/Xray-core/pull/6668)
and [#6735](https://github.com/XTLS/Xray-core/pull/6735) would have expanded
the traffic labelled `bittorrent`. Both closed without merging.

Recheck Xray's current `main` before preparing each independent PR. Start
with the first two, which can stand alone without Wayrill's TUN integration.

1. **UDP sniffing cost.** Reject impossible QUIC headers before allocating
   scratch buffers. Benchmark ordinary UDP and real QUIC separately. Verify
   that FakeDNS recovery and µTP detection still work.
2. **DNS false positives.** Reproduce a 20-byte `ru. IN A` query with ID
   `0x4100` matching a µTP SYN. Validate the DNS question itself. The
   [review of #6715](https://github.com/XTLS/Xray-core/pull/6715#issuecomment-5520402051)
   questioned assuming every client sets the SYN acknowledgement number to
   zero. Include the failing packet and a valid µTP control.
3. **µTP after DHT.** Replay `get_peers` followed by a µTP SYN on the same
   socket to the same endpoint. Show that the peer can take a different
   route while DHT keeps its original route. Discuss UDP dispatch reuse
   and FullCone behaviour with maintainers before porting X15.
4. **Encrypted TCP.** Keep this heuristic in Wayrill until a portable way
   to verify the same process owns both flows is available. Include
   [libtorrent's TCP retry after µTP fails](https://github.com/arvidn/libtorrent/blob/RC_2_1/src/peer_connection.cpp#L4376-L4404)
   with DHT disabled and a TCP-only negative control. Test multiple
   clients and operating systems, including unrelated connections to the
   same endpoint, before proposing an opt-in feature.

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
