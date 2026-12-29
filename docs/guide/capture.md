# Windows traffic capture

Start with one input. Confirm a new connection reaches the intended route before adding a second. The best choice depends on who opens the socket.

| Traffic to capture | Entry point | First check |
| --- | --- | --- |
| One client with HTTP or SOCKS settings | Proxy inbound | Confirm its address and port in that client. |
| Programs that honor Windows proxy settings | Proxy inbound plus a Windows proxy assignment | Check the scope and the selected listener. |
| Programs that ignore proxy settings, including UDP | Host TUN | Check the uplink and adapter DNS. |
| Devices sharing this PC’s connection | [ICS TUN](sharing.md) | Verify native sharing from a client before the handoff. |

For package, service and child-process rules, use **host TUN**. If an app explicitly connects to your proxy, that connection can follow the proxy path even with TUN enabled. Inspect the filter attached to the actual input.

Wayrill skips unsupported nodes and their connections when opening a graph. If
an old graph relied on a retired capture node, add a TUN adapter and connect
its Data and DNS outputs before starting routing.

## Use a local proxy

Add a **Proxy** inbound and choose SOCKS, HTTP or Mixed mode. Mixed accepts both
on the same port. The default local listener is `127.0.0.1:10808`.

Connect Data to your outbound or traffic filter. Connect DNS to a handler when
DNS reaching this proxy should use your DNS graph. Start routing, then point an
app at the listener or use the Windows proxy assignment below.

Listeners can use public addresses and ports from 1 to 65535. If other clients
will connect, choose the intended listen address, authentication and Windows
firewall access. A loopback listener accepts this PC only.

## Capture the host with TUN

Load **TUN → Direct** for a complete starter, or add **TUN adapter** from Local capture
and connect its Data and DNS paths. The default adapter name is **Wayrill-TUN**.

In the TUN editor:

- **Capture this PC · IPv4 + IPv6** supplies the dual-stack capture routes.
  **Capture IPv4 only** leaves IPv6 outside this capture scope.
- **Uplink** chooses the underlying Internet path. **Automatic · current Windows
  route** follows eligible Windows routing; choose a specific adapter when that
  choice is intentional.
- **DNS** must point into the captured scope if requests should reach the
  connected DNS handler. A loopback resolver can bypass it; see [DNS](dns.md).

Apply/Start creates or reuses Wayrill's adapter and installs its owned settings.
Stop removes those active settings and parks or removes the adapter according
to the management mode. Other VPN adapters are not Wayrill-owned resources.

Automatic uplink selection reconciles network changes. An explicitly named
adapter is not silently replaced by an unrelated interface when it disappears.
Use **Service → Status** and **Help → Application logs** to inspect waiting or recovery states after
a Wi-Fi or adapter change.

### Traffic priority

Open **TUN adapter → Traffic priority**. Under **Background**, choose **Add apps…**, select your torrent client and click **Done**. Use **High** for an interactive app. You can also enter destination ports such as `443, 5000-5010`. Ports apply to both TCP and UDP. Prefer an application rule when several apps use the same port.

When traffic priority is active, TCP and UDP to destination ports 53 and 853
always use **High**, including queries from Background apps and shared devices.
This covers standard DNS, DNS over TLS and DNS over QUIC. DNS over HTTPS on
port 443 follows the usual rules because it shares that port with web traffic.
Xray's own resolver requests bypass the TUN scheduler.

For other traffic, an application match takes precedence over a port. High wins if the same process matches both application lists. All other host connections use normal priority. For devices using Internet sharing, choose **Traffic priority for shared devices** in **ICS TUN**. Apply the graph to activate the changes.

Background starts initially share a budget of about 240 new TCP connections and 500 new UDP destinations per second across both adapters. Wayrill can admit more when lookups are fast and slow down when applications wait. If many peers are slow to answer, Wayrill also limits how many Background TCP connections can be opening at once. Established transfers, UDP and higher priorities do not consume these slots. This works even with both bandwidth limits blank. Priority never changes a routing rule or outbound.

**If browsing slows down during large transfers**, expand **Bandwidth limits** on either adapter. For example, try 18 Mbit/s for a connection that reliably uploads at 20 Mbit/s. Leave the other direction blank if it rarely fills up. Limits apply to TUN and ICS TUN payloads together. If both adapters specify a limit, the lower value wins for that direction. Allow headroom for tunnel overhead and other devices. Download pacing cannot remove a queue that has already built up at your provider.

Under a limit, High, Normal and Background share capacity in a 4∶2∶1 ratio when all three have waiting traffic. Idle capacity goes to active transfers. Within each priority, local and shared traffic get equal turns by byte count, even if a torrent has many more connections. Sustained queues shorten TCP turns and can cause late UDP packets in a backlogged stream to be discarded.

In **Traffic statistics → Priority**, compare **Queued starts** and **Avg. wait** across priorities. If Background has queued starts while High has none, the scheduler has delayed some background work and let high-priority traffic start immediately. The smaller **waiting** count appears only while requests are queued. The average covers completed waits, including cancellations. A dash means no average is available.

**Rejected** includes starts turned away by a full queue. For Background TCP, it also counts unanswered attempts cancelled to make room for new ones and starts refused to leave Windows ports available for other apps. Wayrill eases these limits automatically as ports become available. If reachable peers often fail to connect, lower the connection rate in your torrent client.

Expand **Queue diagnostics** for application lookups, long waits and UDP drops. For example, **p95 / p99** of **≤16 / ≤50 ms** means at least 95% of the recorded waits finished within 16 ms and at least 99% within 50 ms. Setup waits exclude application lookup time. Bandwidth waits appear only when a limit is set.

**Since** shows when the current priority measurements began. Before reproducing
a slowdown, click **Reset priority counters**. The next fresh sample
starts a new period for both adapters. Active connections, queued work,
traffic totals and chart history are preserved. Restarting routing also
starts a new period.

When new pages stall, expand **TCP setup** under the affected adapter. Compare
the **High** and **Background** columns. A long **Application lookup** means
Wayrill waited for Windows to identify the app. If **Route selection** is
slow, compare **Routing DNS** to see how much time lookups took. DNS is
already included in route selection.

Each cell shows the average followed by upper bounds for p95 and p99.
A 16-second timeout falls in the **≤20 s** bucket. The average uses the
measured durations, so it can distinguish two sets of attempts in that bucket.

**Connected**, **Connect timeout**, **Connect cancelled** and **Connect error**
count completed socket attempts. A cancelled attempt ended early, for example
when an app stopped waiting for a peer. A refusal counts as an error. Retries
can produce several attempts for one request, while a reused tunnel can carry
many requests without opening a new socket. A high count of unsuccessful peer
attempts alone cannot tell you how many pages failed to load.

**Time to first reply** includes setup and any wait for the client to send
data or the server to answer. Only connections that returned data contribute.
Chained filters can make several routing decisions per connection. Each row
has its own sample count, so the percentiles cannot be added together.

To turn scheduling off, clear both limits and the host lists and ports, then
return sharing to **Normal** and apply.

### Retain or remove adapters

Open **Settings → TUN adapters…**. **Keep and reuse** disables retained adapters
on Stop and enables them on the next start. **Disposable** removes used adapters
when routing stops. Stop routing before changing this mode.

The same window lists Wayrill-owned adapters and offers removal when safe,
including an unused adapter whose node was deleted from the graph. Renaming a
TUN node changes its adapter name while preserving the owned adapter identity
when reuse is possible. Read a startup error before deleting adapters as a
general repair: deletion also removes evidence needed to diagnose it.

### Other VPNs and Direct

A Direct outbound uses an upstream interface; inspect the interface shown on its
card or select one explicitly in **Network Interface**. “Direct” does not prove
that another VPN's Windows routes are bypassed.

For a VPN carried inside Wayrill, the outer Xray connection must keep a working
upstream path rather than entering its own TUN again. Check both applications'
routes and interface choices. The beta's coverage of VPN combinations is limited.
TUN ICMP echo uses the direct upstream, so Windows ping does not measure the
selected proxy's latency. Use [outbound tests](testing-statistics.md) for that.

### Windows NAT sessions

If Windows NAT is carrying traffic from a VM, **Separate Windows NAT traffic**
adds **NAT Data** and **NAT DNS** outputs to the host TUN. Connect them to the
intended guest paths, for example Direct for guest data, instead of relying on
the host application's process rules to distinguish translated sessions. This
requires sessions the Windows NAT integration can identify; it does not add
per-client identification to ICS sharing.

## Assign Windows proxy settings

Open **Settings → System traffic capture…**. These panels change Windows settings
immediately; they do not wait for graph Apply. For a Graph input assignment,
start the graph first and choose an active compatible Proxy inbound.

| Panel | Choose it for |
| --- | --- |
| **Windows proxy** | Apps using the Windows default LAN proxy, PAC or automatic discovery. Scope can be Per-user or Machine-wide · all users. |
| **Environment** | Programs reading `http_proxy`, `https_proxy`, `ftp_proxy`, `all_proxy` and `no_proxy`. Choose This user or System. |
| **WinHTTP** | Programs using WinHTTP settings. Legacy machine, Machine · advanced and This user · advanced are separate channels. |

**Set** installs the chosen assignment. **Clear** clears the selected channel's
settings. **Restore previous** restores the prior assignment that Wayrill still
owns. None is a universal “remove every proxy from Windows” action. Switching
Windows proxy scope restores the previous Wayrill assignment before changing
the scope. A machine-wide scope applies to all users, so review that choice when
other accounts use the PC.

Another app can change these settings. If Wayrill reports External changes,
review the current values and its restore/keep choices. Stop restores settings
only where ownership still matches; it preserves unrelated edits.

### After changing proxy environment variables

Restart the app so it reads the new values. If you launch it from a terminal,
open a fresh terminal from Start first. A new tab in an existing terminal can
inherit the old values. If the app still sees them, sign out and back in.
Windows services may need a restart to pick up system changes.

User variables override system variables. Check both scopes if clearing one
appears ineffective. For clients that support these conventions, `socks5h` lets
the proxy resolve names and `socks5` requests local resolution.

### Inspect WinHTTP by channel

Start with **Legacy machine** when investigating an ordinary machine-wide
WinHTTP proxy. An advanced user channel can be Off while the legacy channel
still contains a proxy. Clear the channel that actually holds the assignment.
On supported Windows versions, advanced channels also expose automatic settings.

Use the panel's diagnostics when a state is unfamiliar. Include the selected
channel and raw diagnostics in a report; localized command output alone should
not be interpreted as proof that another scope is off.

## Loopback permissions and app protection

In **Loopback**, select the packaged Windows apps that need AppContainer
permission to reach a local proxy, then choose **Apply permissions**. Search and
selection prepare a change; Apply commits it. These permissions are system-wide
and remain after routing stops. They are separate from the routing rule that
keeps `127.0.0.0/8` and IPv6 loopback local, subject to explicit Block rules.

In **App protection**, select executable paths or Windows packages. A package
rule covers AppContainer traffic and executables in the installed package,
including full-trust desktop apps and their bundled helpers. Add any networking
helpers installed separately.

With **TUN bypass protection active**, selected apps must use the host TUN
for destinations routed to it. If the adapter disappears, Windows already
has the rules to block those connections on other interfaces. A graph rule
can still send traffic through **Direct** because Xray makes that connection.
Loopback and intentional split routes, such as a more specific route to a
local network, remain available during automatic adapter recovery.

Wayrill tracks changes to the host routing table. Allow a moment for split
route edits to take effect. During a planned restart or upgrade, Wayrill
temporarily blocks all non-loopback traffic for selected apps until routing
is ready. **Stop** releases protection. With only a proxy or ICS TUN,
protection applies to those planned transitions only.

Versioned installations follow updates automatically. The service checks the
selected installation every 30 seconds and again before arming protection. It
recognizes numeric version folders (including `app-` versions) and hash-named
version folders, updates the displayed executable path, and protects both old
and new installed versions during a transition. It does not search the whole PC
for another executable with the same name. Package rules follow installed
versions through the Windows package inventory. After moving an app to a different
installation directory, select its new location.

If an interrupted update leaves selected apps blocked, finish installation or
start the service and explicitly Stop. Collect [diagnostics](troubleshooting.md)
before changing unrelated firewall rules.
