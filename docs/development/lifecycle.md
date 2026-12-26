# Runtime lifecycle

A timeout means the caller stopped waiting. The mutation can still complete.
Keep its reservation until the executing work finishes. Correlate late receipts
with the operation that produced them. Progress, a stale snapshot and process
exit each provide different evidence from a completed mutation.

## Activation

The [transaction](../../service/daemon/src/activation.rs) tests failure after each
mutating stage. The [kernel adapter](../../service/daemon/src/kernel/activation.rs)
decides which resources must survive a rollback. When adding a component, ask
what authority the previous runtime will need if the candidate fails halfway.
Choose its [retirement policy](../../service/daemon/src/lifecycle.rs) before adding
cleanup. Explicit Stop, replacement and process shutdown have different owners
for what remains.

A rule update can leave existing flows on their old handlers. Test a fresh
connection as well as one established before Apply. Never substitute a Direct
route to make a health probe succeed.

## Internet sharing

A router restart must keep the native forwarding barrier. A user switching
sharing off intends it to stay off. An absent adapter at boot gives no evidence
of that intent. When ownership is uncertain preserve the foreign state and
surface the conflict.

Windows can reload persistent IPv4 forwarding on the old uplink after reboot
while the public sharing role is still suspended. There is no role to release
to clear that flag. Repair only the active row after verifying the saved pair,
the inherited barrier and the ICS handoff. A live external change grants no
such authority.

For lost replies, start with the [keeper](../../service/daemon/src/tun/keeper.rs)
and [sharing guard](../../service/daemon/src/tun/sharing_guard.rs). For application
and proxy recovery, check each channel's journal independently. One confirmed
restore cannot establish ownership of another channel.

## Pool and upgrades

A published file, an enrolled selection and an applied revision can each advance
separately. Exercise a lost acknowledgement both before and after the durable
write. Retry must preserve newer local edits and the last working profile.
See [subscriber recovery](../../service/daemon/src/subscriptions/pool.rs),
[upgrade recovery](../../service/daemon/src/upgrade.rs) and
[unattended operation](reliability.md).
