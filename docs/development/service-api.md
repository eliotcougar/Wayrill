# Local service API

For covered request shapes, start with the [wire schema](../../service/api.schema.json),
[protocol types](../../service/protocol/src/lib.rs) and [framing](../../service/ipc/src/lib.rs).
[Command classification](../../service/protocol/src/command.rs) covers operations
that need coordinated scheduling. The [dispatcher](../../service/daemon/src/kernel.rs) and [fast path](../../service/daemon/src/main.rs) also handle methods outside this schema.

An authenticated pipe identifies the caller. Each privileged command still needs
an authorization decision. A browser-originated request must stay bound to the
calling browser. A destination observed on this PC cannot establish which tab
or application originated the matching connection.

When extending the [desktop client](../../src/serviceClient.ts), distinguish a
lost reply from a failed command. Reconcile current state before resubmitting
a mutation. A newer revision can invalidate a caller's prepared changes even
when the UI still shows the old selection. See [lifecycle](lifecycle.md).
