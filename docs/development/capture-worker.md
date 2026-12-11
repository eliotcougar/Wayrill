# Windows attribution worker

`service/capture` builds `wayrill-attribution.exe` in a separate GPL-3.0-only
Rust workspace. The coordinator verifies its package manifest before starting it
in a one-process, 512-MiB, kill-on-close job. Fixed commands use inherited
UTF-8 JSON pipes. The authenticated loopback TUN bridge supplies process and
Windows NAT socket ownership to Xray.

Regular TUN and timezone discovery share a service-owned worker. Routing
commands use the original control pipe and stay ordered. The service transfers
a separate pair of private handles for read-only timezone scans, so a stalled
scan or a large inventory reply cannot delay observer health checks. A scan
timeout abandons its reply while the lane drains the same request. If the lane
stays blocked or disconnects, timezone discovery temporarily uses a contained
read-only helper and returns to the shared channel once it responds. The ICS
keeper retains its own contained helper for Windows sharing operations.

## Build and corresponding source

Run `tools/Build-Capture.ps1` with the prepared Rust/MSVC/Windows SDK environment.
The leaf workspace uses optimization level 3, LTO and static CRT. The build
checks formatting and strict Clippy and runs the workspace tests by default.

`attribution-source.zip` contains the exact worker sources, lockfile, build
script, notices and vendored dependencies for an offline rebuild. The
[source README](../../service/capture/README.md) lists the commands, and
`provenance.json` records the original adapted v2rayN sources.

## Ownership and recovery

The worker observes process generations, reads native owner tables and performs
fixed catalogue, Loopback permission and sharing operations. It publishes only
complete ownership snapshots. PID reuse is distinguished by process generation.
An ended observer stops authorizing new flows. See [Windows capture](windows-capture.md)
for process reconciliation and ancestry invariants.

Timezone discovery can reuse a recent, complete native process inventory from
TUN. It falls back to its own read when the shared inventory is unavailable or
stale. The timezone lane applies its owner and session checks independently of
routing policy. An explicit routing Stop gives an in-flight health check a
bounded window to drain and retires the observer while timezone discovery still
needs the helper.

The coordinator owns settings journals, sharing intent and activation order.
Native ICS mutations run on an owned STA thread and stream request-correlated
phase observations. Valid observations renew inactivity waits. Slow Windows
calls cannot trigger overlapping rollback. Interrupted mutations are reconciled
against observed Windows state before a subsequent mutation.

Explicit retirement sends the worker Stop before ending its job. A timed-out,
malformed or disconnected exchange permanently invalidates its transport.
See the [lifecycle contract](lifecycle.md) for settings recovery and TUN
retirement.
