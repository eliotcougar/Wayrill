# Test routes and inspect traffic

Use outbound tests to check a server or assembled route. Use Traffic statistics
to measure traffic passing through Wayrill, and a filter's Traffic log to explain
why a connection took its route. Each answers a different question.

## Pick the right measurement

| Question | Tool | What to verify next |
| --- | --- | --- |
| Will my rule match? | **Service → Routing playground** | Try the same destination from the real app. |
| How does Wayrill resolve this name? | **Service → Test this domain** | Confirm the app uses the graph’s DNS handler. |
| Which server was selected? | **Traffic log** in the relevant filter | Look at the process, output and observed group member, where available. |
| Can the exit reach the test site? | Delay, UDP and speed tests | Test the affected service separately. |
| What is moving right now? | **View → Traffic statistics** | Compare the source and outbound over the same period. |

## Run an outbound test

Delay tests and speed tests have distinct icons. They are available on the main
toolbar, in Stash, and in an outbound node's right-click menu. Block is excluded.
The result window also has per-row buttons to repeat either test without closing
it. Testing a subset retains other entries' earlier results.

| Test | What the result tells you |
| --- | --- |
| Delay | Time to receive HTTP response headers over an already established connection. |
| Country / exit IP | The address and country reported by the selected lookup service. |
| Optional UDP | Whether the chosen UDP probe received an acceptable response. |
| Speed | Download throughput measured after the connection is established and the first download data arrives. |

The main-screen test expands the graph's policy candidates, deduplicates
outbounds and tests chains as assembled routes. Stash actions let you test
individual entries or the current tab's set. A speed test of a policy group uses
its current winner. A chain test traverses its configured sequence of hops.

A slow lookup or tunnel setup can delay completion without increasing the displayed warm delay or lowering the measured download rate. The UDP result is a separate yes/no check. Its elapsed time does not count toward the delay. Do not compare a single manual result directly with a group summary collected on another schedule.

Testing Direct uses its resolved upstream. Inspect the interface on its card or
choose it explicitly if another VPN changes the result. A successful HTTP test
does not prove that UDP or every destination will work. A test failure can also
come from the chosen endpoint being blocked or unavailable.

## Choose test destinations

Configure tests under **Settings → General settings… → Outbound tests**.

- **Latency test URL** should return a small successful response and keep the
  connection open for the measured request. **Delay unavailable** means the first
  request succeeded but the established connection could not provide a measurement.
- **Test UDP with delay tests** adds the UDP probe. Choose a **UDP test
  destination**. The UDP badge shows whether the selected STUN server or DNS
  resolver replied over UDP. The delay column uses only HTTP response time.
- **Country / exit IP URL** expects a supported JSON response. Leave it blank
  to disable that lookup.
- **Speed test URL** should point to a download file.

Each field has an editable dropdown with suggested destinations. Opening its
menu shows the full list; you may type a different value. The latency suggestions
are also available for Observatory probe URLs.

Speed tests download for up to five seconds or 256 MiB per route and consume
real bandwidth. Test a small selection first on a metered connection. Endpoint
location, remote load and your local link can all limit the result.

## Explain a route or test DNS

Open **Service → Routing playground…**, or right-click a node and choose
**Evaluate route…**. Select the edited graph or the applied revision, choose a
traffic source, and enter a destination, port and network. The result identifies
the first matching Xray rule and outbound or policy group. A linked filter rule
opens its editor. This evaluates routing; it does not send an application
connection or prove that its destination is reachable.

Expand **Application and connection details** to supply an executable, its
parent chain, a Windows app/service identity, source address or resolved
destination IPs. These values describe the flow you want to simulate. If Xray
needs IPs and none were supplied, or application identity is missing, the result
is marked provisional. Policy-group selection is reported without rotating the
running group's winner. Native Lua routing scripts and native `self/`/`xray/`
process identities cannot be simulated by this tool.

For DNS, choose **Service → Test this domain…**, use a DNS node's right-click
menu, or click **Test this domain…** in a DNS editor. Choose the handler, domain
and record type. Unsaved DNS editor settings can be tested without applying them.
The original DNS destination matters for policies that forward the original
query; normal A/AAAA resolution uses the handler's configured resolvers.

The test uses Xray's DNS outbound and resolver logic, including request policies,
static hosts, expected-IP checks and fallback. It shows returned records, TTLs,
response code and resolver activity. FakeDNS answers are labeled synthetic test
mappings. Each test has fresh caches and mappings; policy observations also start
fresh and may initially select a fallback. No test applies the graph, restarts
active routing or configures a network adapter. DNS probes do send real requests
through the selected configuration's outbound paths.

## Read card results and observations

Delay/UDP results appear on outbound cards. The UDP marker is shown only when a
UDP test was performed: green for success and struck through for failure.
Country information belongs to the exit-IP details.

An Observatory connection can keep health/delay data current for a server, chain
or policy group. Group summaries use the lowest available delay for latency/load
strategies and an average for random/round-robin. Those summaries describe
observed candidates; they are different from a speed test of the current winner.
Missing data is not a zero-millisecond result.

## Inspect live traffic

Open **View → Traffic statistics…** or use the button beside the live
upload/download rates at the bottom right of the main window. The window includes overview totals and rate history,
plus **Traffic sources** and **Outbounds** tables.

Open **Units & graph** to choose the units for rates and totals and the style of the rate history.
**Bars** holds each average across its measured interval. **Sawtooth** connects samples with straight
lines. **Smooth** rounds the transitions while preserving the measured peaks. All three leave gaps
where measurements are missing. Wayrill remembers these choices and also shows them in
**Settings → General settings → Traffic display**.

Click a table header to sort and click again to reverse the order. Wayrill remembers the sort order.
A dash means a rate measurement is unavailable. A measured zero means the sampled route was idle.

These are observed payload counters through Xray, not a complete Windows adapter
meter. Policy groups, aliases and chains are compiled routes, so a graph card
does not necessarily correspond to one independent network counter. Do not add
every composite/member row together as if it represented unrelated traffic.

**Core session total** starts over when Xray restarts. **Total since** includes
traffic across restarts and shows when counting began in your local time.
Older counters without a recorded start date show **Total** until you reset them.

**Pause display** holds the display while collection continues. **Reset counters**
starts a new counting period, clears chart history and resets the session and
endpoint counters. Windows counters and your provider's quota are unaffected.
[Priority measurements](capture.md) have their own **Reset priority counters**
button on the **Priority** tab. Either reset leaves the other set of counters intact.

If a rate looks implausible, record the time and whether routing was restarting
or counters were reset, then save [diagnostics](troubleshooting.md). For one
misrouted destination, start with the filter's [Traffic log](traffic-rules.md)
instead of aggregate totals.
