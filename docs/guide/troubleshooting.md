# Troubleshooting

If possible, **save evidence before restarting**. Note the time, app, destination and expected output. Make one fresh connection, check the relevant filter’s **Traffic log**, then use **Help → Application logs**, select **All** for both sources and levels, and choose **Save diagnostics…**. A restart may restore connectivity and erase the observations that explain the failure.

A route in the log proves the router made a decision. DNS resolution, the connection to the exit, a TLS handshake or the remote application can still fail after that decision.

## Find the failing part of the path

| Symptom | First check |
| --- | --- |
| No routing starts | Read Check/Validate and the current error in **Service → Status**. Confirm the complete matching service is installed. |
| An outbound test fails | Try a known working profile and inspect the selected test URL. The server or the test endpoint may be unreachable. |
| Outbound tests pass, but an app fails | Confirm that the app enters the graph through the intended proxy or capture source. Inspect DNS and the filter Traffic log. |
| A destination appears on the wrong output | Inspect rule order, the matched rule and any domain/IP/application alternatives. |
| A destination never appears in the filter log | Reset log filters; check whether traffic reaches this filter at all. DNS, capture or process attribution may fail earlier. |
| Existing connections work, new ones fail | Test a fresh connection and inspect DNS/attribution logs. A still-open connection does not prove that new connections can be created. |
| Direct reports an unexpected exit IP | Inspect its resolved interface and other VPN routes; choose the intended interface explicitly if needed. |

Check finds graph problems, Validate checks the generated configuration, outbound
tests exercise a server path, and a real app request checks capture plus routing.
A Windows “Internet available” indicator is not a substitute for these checks.

## Routing stopped or keeps recovering

Check the routing state in **Service → Status**. The Windows service can be running while routing is stopped. If recovery is active, inspect the reported uplink and adapter. After sleep or an interface change, an explicitly selected interface may be temporarily unavailable. Restore it or choose a working one. **Stop** cancels the current routing intent.

For a managed graph, click the Pool indicator to distinguish a failed refresh from failed routing. A check that retains a previous delivery does not imply that routing was started. See [Pool recovery](join-pool.md#when-a-delivery-cannot-be-used).

## Why are there two attribution processes?

With sharing enabled, one **wayrill-attribution.exe** handles local process attribution and timezone requests. The ICS keeper can run another copy for Windows sharing operations. Adding rules or filters does not create another process observer.

**wayrill-tun.exe** runs the graph when regular TUN, ICS TUN or both are active. A packet helper serves each adapter. **xray.exe** can also appear during tests and validation. When investigating load, record process names, memory and handle counts during the problem and after new connections subside. A torrent can have many pending connections even at a low data rate.

## Rebuild after a failed recovery

If Stop and Start cannot get past an interrupted activation or upgrade, open
the working graph you want to use. In **Service → Status…**, choose
**Rebuild routing…**. Wayrill validates the graph, backs up the old runtime
state and recreates its capture adapters before starting that graph. Your
editor graphs and Stash are kept.

This repair interrupts connections and clears Wayrill's stale traffic-leak
filters. If the replacement fails after teardown, routing stays stopped and the
previous profile is available for a manual Start if it is valid. The same
recovery applies if the service is interrupted while activating the replacement.
Affected applications can connect directly during the repair. Use it from the
local desktop if Wayrill carries your remote session. The selected
graph still needs a usable uplink and working outbounds. If the service is
offline, repair the Wayrill installation first so it can accept the graph.

## TUN is running, but sites do not open

1. Open the TUN node and verify its **Uplink**. A named adapter must exist and
   provide the intended upstream. Check Direct's interface as well.
2. Confirm Data reaches a usable outbound or Traffic filter. A disabled source
   keeps its links visually but does not capture traffic.
3. Follow DNS from the adapter setting to its handler, selected DNS server group
   and Query traffic route. A loopback resolver can bypass the handler; a DoH
   hostname may need bootstrap. See [DNS](dns.md).
4. Reset the filter's Traffic log filters and try a fresh request. If no row
   appears, inspect Application logs for capture and attribution messages.
5. Check other proxy/VPN settings. Start with one capture mechanism before
   investigating a combined setup.

If Windows ICS is enabled, use the [sharing workflow](sharing.md); repeatedly
changing the native pair while Wayrill is handling it can create a real conflict.
If startup reports an existing adapter or ownership problem, collect logs before
deleting devices. **Settings → TUN adapters…** manages safely removable owned
adapters, including ones no longer present on the graph.

## An application rule does not work

Check the exact executable path and whether a separate child/helper performs
networking. A launcher and its network process can be different files. Enable
child-process matching where appropriate and verify the process is observable.
Services and packaged apps have their own selectors.

Ambiguous TUN ownership is a separate policy, with Block as the default. Allowing
it sends the connection to the configured ambiguity route; it does not make a
process-specific rule match an unknown process. Remote proxy clients and ICS
clients do not have local process identities.

When an app works after disabling its process rule, record the failing time and
save logs with that rule enabled. If the connection never reached the Traffic
log, a wrong output is not yet established as the cause.

## A resource, subscription or Windows setting looks wrong

- **Missing GeoSite/GeoIP group:** verify the selected default file or explicit
  `ext:` file. Inspect update warnings. A rule emptied by missing positive
  entries is skipped/disabled, so later rules or fallback may now be used.
- **A refreshed subscription lost candidates:** inspect the name filter,
  Remove unreachable servers results and the group's fallback. Explicit uses
  and locks are protected differently from filtered membership.
- **WinHTTP appears Off, but a proxy remains:** inspect Legacy machine and both
  advanced channels. Clear acts on the selected channel only. Save its raw
  diagnostics for unfamiliar output.
- **Environment proxy changes do not take effect:** check both user and system
  scopes, then launch the app with an updated environment. Existing processes
  can retain older values.
- **Windows settings show External changes:** review the current values and
  restore/keep choices. Wayrill deliberately preserves settings it no longer
  owns. See [Windows capture](capture.md).

## Read and export application logs

Open **Help → Application logs…**. **Sources** and **Levels** are checkbox
filters, each with **All** at the top. Reset filters when you need the full view.
The window updates while open; Pause freezes the display while collection
continues. Resume shows the latest retained entries from the bounded history.

The networking service collects Xray messages. Look here for core output. You do not need a separate `xray.log` beside the executable.
The default core log level is warning. For a specific investigation, change
**Settings → General settings… → Core, routing & policy → Core log level**, save
and Apply. Restore a quieter level afterward if detailed logs are no longer
needed.

**Open folder** opens the relevant component's log directory. **Save diagnostics…**
exports retained history matching the selected sources and levels. For a full
report, select All in both filters first. When connected, the full report
also includes available TUN and ICS queue counters and TCP setup timings.
Filtered exports contain only the matching log entries. You can still open
folders and export retained logs while the service is unavailable.

| Component | Windows folder |
| --- | --- |
| Desktop | `%LOCALAPPDATA%\app.wayrill.desktop\Logs` |
| Networking service and sharing | `%ProgramData%\Wayrill\Logs` |

If routing drops and then recovers, choose **All** under **Sources** and click
**Open crash folder**. Look in `%ProgramData%\Wayrill\Logs\Crashes` for a
report from the time of the interruption. Selecting only desktop entries opens
the desktop crash folder instead.

The service, sharing worker and desktop each keep their eight newest reports,
separate from the rotating logs. A core crash report can include memory
counters, an exit code and the beginning and end of a runtime stack trace.
**Save diagnostics…** excludes these files. Review the relevant report
before sharing it.

The filename identifies the process that wrote the report. Check `component`
and `details.pid` to see which process exited. For Xray exit code 74, look
for `details.tunError`. A failed read on `WAYRILL_PACKET_RX` points to the
regular TUN adapter and `WAYRILL_ICS_RX` points to the sharing adapter.
An end-of-file error means the packet channel closed. A nearby adapter
report may explain why.

Logs rotate, and the installation owner can read the service logs. Protected
profiles remain restricted. Logs and exported configuration are different:
a diagnostic export is not a backup of your graph.

## Report a useful problem

Include the Wayrill/core versions, Windows version, approximate failure time,
capture mode and reproduction steps. Explain the intended route and what the
Traffic log showed instead. For lifecycle failures, say whether they followed
Apply, Stop, an update, reboot, sleep or an uplink change, and whether ICS was
enabled.

Export logs near the failure before older entries rotate out. A minimal sanitized
graph helps when the issue depends on topology. Review attachments for passwords,
private keys, subscription tokens, paths and destinations; graph exports can
contain credentials. Log masking is configurable and is not a guarantee that an
attachment is safe to publish.

Use [GitHub issues](https://github.com/eliotcougar/Wayrill/issues/new/choose) for
ordinary reports and the [security reporting process](../../SECURITY.md) for
security vulnerabilities.
