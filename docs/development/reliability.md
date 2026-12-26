# Unattended routing

The failure case to design for is a machine nobody can reach until routing
recovers. A retry budget can bound work per attempt. It must never silently
turn a long outage into a permanent Stop.

[Recovery tests](../../service/daemon/src/recovery.rs) distinguish explicit Stop,
a same-session service restart and a new boot with pre-sign-in startup enabled.
A process that starts and immediately dies is still part of the same outage.

For a live test, disconnect the editor, interrupt an active connection, then
restore the missing prerequisite. Check the selected exit and a deliberately
blocked destination throughout. Repeat after Stop. An idle service, green status
or working website alone cannot prove the intended route or rule out a bypass.
