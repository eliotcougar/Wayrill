# Per-app timezones

A browser can cache its zone before the service can send a live update. Compare
a cold start with a live change and a full relaunch after switching Off. Check
a newly created formatter and an existing one, both winter and summer offsets,
and the browser's actual IANA name. Multiple names can share a Windows zone.

[Startup registration](../../service/daemon/src/timezone_startup.rs) and
[live reconciliation](../../service/daemon/src/browser_timezone/reconcile.rs)
must recover independently. A transient observation failure cannot revoke the
saved preference. A running process can still have an older provider mapped
after an upgrade.

Use an isolated guest with the [user guide](../guide/timezones.md). Compare x86
and x64 targets. Shared runtimes, brokers, explicit zones, protected processes
and cached defaults can defeat process-level assumptions. Avoid claiming
first-script protection or changing browser sandbox policy to improve coverage.
