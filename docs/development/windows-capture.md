# Windows traffic capture

Host TUN captures local traffic through the Wayrill-managed adapter. ICS TUN
routes shared clients through a separate runtime and preserves the Windows
settings the service owns. Windows proxy assignments and AppContainer
Loopback permissions are independent of those adapters.

Application entries in a rule are OR alternatives. Other fields and chained
rules are AND constraints. Host TUN supplies service, package and child-process
identities. An ordinary proxy input can use Xray’s native process names, paths
and folders. For a shared filter, the compiler keeps only representable
alternatives on ordinary inputs. An unsupported required identity cannot turn
an ordinary rule into a broader match.

Port-53 traffic is DNS when it reaches a connected DNS path. Encrypted DNS
remains Data. The Windows DNS Client service can own resolver connections on
behalf of apps, so their socket owner can differ from the requesting process.
See [Windows setup](../guide/capture.md) and [ICS TUN](../guide/sharing.md).

## Process observation recovery

ETW process-event loss and bounded process-queue overflow request a fresh native
process snapshot instead of permanently ending capture. Windows loss counts are
lifetime totals: only a changed count requests another reconciliation. Queued
events are drained before the native read and merged into the same unpublished
snapshot. Existing generation keys, the observation epoch and proven ancestry
survive reconciliation. Current flow ownership recovers from exact native
creation generations and proven parent relationships even when an ETW start was
lost. Missing ancestors or package identity stay
unresolved, so uncertain flows are rejected rather than routed to Direct.
Malformed events and untrustworthy native observations still fail closed.

A complete native process-table poll also reconciles ETW-only processes whose
exit event was lost before their first polling sample. Proven absence starts a
ten-second retention window; it does not fabricate an exact process exit time.
Known ancestors of live children remain available, while later births cannot
inherit from a parent already proven absent. Post-snapshot births and visible
PIDs with unavailable query access are not declared dead. Only a complete,
successful native enumeration establishes absence. This prevents repeated lost
exits from accumulating indefinitely into a process-history capacity failure.

The ETW callback copies validated event fields only. Native image/package
normalization runs on the snapshot reader, cached per batch, so slow drive
resolution does not stall event delivery. The ETW session uses 64-KiB buffers,
64 initially and up to 128; the application queue remains bounded at 32,768.
It requests independent session delivery, so another consumer's full/stalled
session cannot suppress our provider events. Raw QPC timing uses normal per-CPU
buffers instead of serializing producers into a shared buffer. These are the
[documented ETW modes](https://learn.microsoft.com/en-us/windows/win32/etw/logging-mode-constants).
Loss reports include the actual free/allocated/maximum buffer counts, buffer size,
written count and mode to distinguish producer pressure from lost delivery buffers.

Authenticated TUN ownership rejections report their last classification stage
(freshness, socket/NAT visibility, process ancestry, service identity or generation
validation). Reports are limited to one per ten seconds, with a count of intervening
failures; authentication secrets and destinations are never logged. Rejection
still closes the flow without a fallback identity.

The TUN attribution bridge reports its original observer error before a generic
ended-task message. A reported runtime fault is distinct from resource cleanup:
Stop joins and closes every observer, and reports any actual release failure
without repeating the earlier runtime fault as a failed retirement. Successful
retirement leaves owned retained adapters available to the next Start; their
identity/route/Windows-sharing proofs remain mandatory.

Process queues also enforce a 16-MiB payload budget for variable-length identities; process history enforces a 64-MiB identity budget alongside its generation limit. A poisoned observer control remains unusable for attribution but is recovered for teardown, so native sessions and reader threads can still be released.


### Attribution review invariants

New ETW/native identities are merged before the complete native presence sample
is applied and parent links are rebuilt. An absent process with an unknown exit
cannot become a newly discovered child's parent based on its PID alone. Existing
proven child links remain valid; a matching explicit parent sequence or exact exit
lifetime can establish a new link. Parent metadata changes invalidate contradictory
cached links. Absent generations remain available for ancestry/history but cannot
be returned as current socket owners.

The SCM service inventory retains the process generations paired with its read;
cached service PIDs are never rebound to a newer process generation. A reused
selected-service PID remains unresolved until a fresh catalog establishes its
identity. Changing the selected service names refreshes that inventory immediately.
Snapshot-local decision caches borrow the verified service name rather than
allocating it again for each socket.

The TUN bridge verifies the live creation generation for ordinary matched and
unmatched processes before returning an identity. Kernel/accepted flows without
a process key preserve their existing exemption; uncertainty never creates one.

Transiently missing native image/package metadata is retried while the original
generation's handle stays live. Native image queries reuse one bounded 64-KiB
scratch buffer per inventory. Device-path normalization reuses its drive-query
buffer rather than allocating one for every drive letter. Quiet socket refreshes
skip ancestry rebuilding; periodic native polling still maintains history and
absence expiry. Each policy shares an immutable table of compiled identity masks.

Retirement always attempts both trace-session stop and consumer closure, then
joins the reader. Actual release errors survive repeated Close calls and reach
the service instead of being reported as successful cleanup. Windows' successful
asynchronous CloseTrace result is accepted. Scoped orphan reclamation remains the
recovery path after unexpected process termination.

## Explicit TUN ambiguity policy

Traffic filters can explicitly Allow ambiguous host-TUN owners and choose their
Unmatched traffic path or a named output. The compiler reserves an otherwise
unreachable identity outside the complete ordinary mask set and prepares scoped
rules before ordinary filter conditions, while preserving connected DNS branches.
A DNS traffic filter owns its own policy; an unfiltered resolver inherits the Data
filter's choice. The bridge returns that identity
only for a fresh Ambiguous decision. Missing/stale identities, generation changes,
service/NAT uncertainty and observer/authentication failures retain rejection.
No candidate process is guessed. Downstream filters require their own Allow policy;
Block remains the default. The bridge pads ordinary identities if the sentinel
requires a wider encoding. Changing this policy uses the capture-plan
activation and recovery transaction.
