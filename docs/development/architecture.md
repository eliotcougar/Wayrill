# Architecture

Choose the owner by asking who can recover after the editor disappears.

| Decision | Owner | Reason |
| --- | --- | --- |
| Edit, import or undo | [Graph editor](../../src/App.tsx) | A draft may contain unrelated unsaved edits. A Stash update must never publish them. |
| Activate, restore or change Windows settings | [Service](../../service/daemon/src) | Only the service holds the committed profile and ownership journals across sessions. |
| Deploy a server configuration | [Aquifer](../../aquifer/docs/CONFIG-DEPLOYMENT.md) | The remote job must survive a lost SSH session. |
| Publish subscriber intent | [Pool](../../src/pool) | Publishers cannot infer a subscriber's adapters, installed programs or consent. |

A restricted router handles both TUN stacks. Keep adapter ownership and packet
transport separate from proxy credentials. The [ICS keeper](../../service/daemon/src/tun/keeper.rs)
must outlive a router replacement to keep native forwarding suspended. Its
[worker](capture-worker.md) is independent of host process observation.

## Pool delivery compatibility

The supported wire baseline is **0.38.14**. An older reader must be able to ignore
a new optional capability without broadening a rule. For example, dropping the
app from “app AND domain” would route every app visiting that domain. A standalone
domain alternative in “app OR domain” can survive.

[Projection](../../src/pool/deliveryCompatibility.ts) and [subscriber tests](../../src/pool/applications.test.ts)
cover both cases. When adding reader support, review `DELIVERY_READER` in the
[subscriber](../../service/daemon/src/subscriptions/pool.rs). A previously ignored
extension may need reevaluation even when the publisher hasn't changed a byte.
For a wire change, also try the serialized publication in an actual older client.
