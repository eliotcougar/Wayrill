# Runtime lifecycle

Wayrill's service serializes mutations under the kernel lock. Native Windows
ownership remains in the managers and their durable journals. This model gives
those managers a common transition and failure contract; it does not replace
native ownership checks with an in-memory state flag.

The authenticated IPC listener runs independently of native startup recovery.
`service.activity` remains available while the kernel is busy restoring routing;
ordinary commands still use the same serialized kernel and operation gate.
Background maintenance starts only after startup recovery has drained. Listener
ownership also covers initialization failure, so no detached accept loop survives
a failed service run.

## Activation

`activation.rs` owns one sequence:

1. Validate the candidate and choose its plan without retiring healthy routing.
2. Save the protected checkpoint before the first candidate mutation.
3. Retire the scope required by the selected plan.
4. Persist the candidate profile when this is an Apply.
5. Activate and prove readiness.
6. Reconcile owned Windows assignments.
7. Commit by releasing the checkpoint.

Validation/checkpoint failures return directly. Every failure after the checkpoint
runs one guarded inverse. The response identifies the failed phase and preserves
both the initial cause and any recovery failure. A failed inverse retains the
checkpoint; a later Start/Apply cannot overwrite it. Explicit Stop can complete
recovery. Revision checks and monotonic rollback revisions are unchanged.

`kernel/activation.rs` owns the candidate and one immutable `PreviousRuntime`:
profile, prior running state, bootstrap addresses and FakeDNS authority. The old
authority remains alive until the whole transaction commits, rather than only
until a candidate core becomes ready.

Identical healthy Apply/Start can return after health/ownership checks. When a
transaction is needed, exactly one `ActivationPlan` is selected:

| Plan | Changed scope | Inverse |
| --- | --- | --- |
| Rename | Owned adapter aliases | Restore old aliases |
| Rules | Routing tables | Restore the previous tables; use guarded runtime recovery if a control channel fails |
| Replace, preserve network | Runtime cores and required companions | Replace with old runtime using existing owned network |
| Replace, reconfigure | Runtime and required Windows network ownership | Guarded restoration and old runtime activation |

An unsuccessful in-place inverse escalates to guarded replacement. A failed
network-preserving inverse may attempt one cold recovery. Native ownership
proofs still apply; neither path overwrites foreign Windows edits. All successful
inverses use the same profile restoration and settings/checkpoint completion.
If routing was restored but settings or checkpoint completion still fails, the
supervisor retries the pending inverse; a healthy process alone cannot clear it.

Start/Restart and resource reload use the same transaction with `Restart` intent;
they retain the applied revision and deliberately replace the runtime. Apply
allows an in-place plan and advances the profile revision. There are no independent
"allow live" and "replace profile" flags to combine accidentally.

## Retirement and faults

Callers supply a `Retirement` intent rather than independent restore/retain
booleans. The shared policy is in `lifecycle.rs`.

| Intent | Windows proxy assignments | Packet capture / TUN network | FakeDNS authority |
| --- | --- | --- | --- |
| Explicit Stop | Restore still-owned values | Retire; hand back only when sharing is enabled | Release |
| Windows/service shutdown, Running intent | Retain | Retire; suspend sharing for recovery | Release |
| Unexpected service exit, Running intent | Retain | Retire; suspend sharing for recovery | Release |
| Replace, preserve network | Retain | Retain network; replace runtime | Retain until commit |
| Replace, reconfigure | Retain | Retain WinDivert handle; reconfigure TUN network | Retain until commit |
| Replace, resolve endpoints | Retain | Retire capture before native DNS; suspend sharing | Retain until commit |
| Main-core fault | Retain | Retain healthy workers and network | Retain |
| Capture, TUN or network fault | Retain | Retire dependent routing; suspend sharing for recovery | Retain healthy authority for recovery |
| FakeDNS fault | Retain | Retire dependent routing; suspend sharing for recovery | Release failed authority |

Core state is a typed enum, serialized as the existing lowercase API strings.
`core.failureSource` identifies a health fault (`core`, `fakeDns`, `capture`, `tun`
or `network`); it is null after a successful start or explicit retirement.

Health evaluation handles one fault per tick, preserving its cause across
cleanup. Desired routing and recovery phase are separate: faults schedule the
single service-owned recovery supervisor, with capped backoff and no total retry
expiry. An unavailable or unsafe TUN uplink is rechecked without editing
Windows settings or starting another activation. Routing resumes automatically
once its configured or automatically selected uplink passes the checks. Stop
can be requested while recovery is in progress and runs after the current
lifecycle transaction finishes. A successful spawn does not reset backoff
until sustained health. A failed
main core retains healthy workers, so those workers continue to be monitored.
A subsequent fault retires that scope and is appended to the original error.
Failure retirement emits its terminal failure after cleanup; it does not briefly
advertise a successful Stop. Unexpected child exit retains the committed Running intent.
When a dead relay leaves capture active, an unresolved TUN peer requires fresh
native DNS after retiring capture. Only rollback of the previous live runtime
uses its resolved hosts. Explicit host rules remain part of the applied graph.

This remains an application router rather than an atomic firewall boundary.
Ending TUN or WinDivert capture can release applications to Windows networking.
Retained proxy assignments do not establish that all applications are contained.
ICS has an independent persistent WFP forwarding boundary: packets arriving on
the selected private adapter may be forwarded only to the owned sharing TUN.
Xray's own outbound sockets are unaffected. Apply, rollback, failures, keeper
EOF, service shutdown and upgrades suspend sharing; none authorize native ICS.
Disruptive transitions first block IP ingress on that private adapter, including
requests to Windows' local ICS DNS proxy. Ingress resumes only after Wayrill's
runtime is ready; the forwarding boundary remains throughout the routed run.
Only explicit Stop or manual sharing recovery records durable native-handback
permission. Protection is removed after that requested retirement succeeds.
The verified installer helper arms this boundary before retiring older services,
whose legacy Stop may otherwise briefly activate native sharing. A canceled or
failed upgrade retains protection until routing resumes or explicit handback.
The coordinator reconciles prior sharing ownership. A fresh keeper only loads
that state during construction. Foreground native work runs inside its correlated
command handler; periodic inspection reports separate maintenance activity while
a command waits for that inspection to finish.

Opt-in app protection adds a separate service-owned WFP barrier around disruptive
transitions. Arm it before retiring routing; readiness and owned Windows settings
must be proved before release. Failed cutover retains the barrier during recovery.
A failed arm must not retire an intact prior generation. Persistent filter
ownership is independent of process/job lifetime. Explicit Stop releases it;
installer retirement retains it across SCM Stop and replacement. This does not
provide continuous containment between transitions; see SYSTEM-TRAFFIC-CAPTURE.md.

Before an in-place upgrade retires the service, setup saves the installed
service payload and its startup mode under protected ProgramData. A Windows
scheduled task takes over if that setup process exits during replacement. It
restores the verified backup or starts the verified replacement if setup reached
that point. It uses the existing routing handoff and leaves mutable geodata and
the applied profile in place. Successful setup or recovery retires the task and
backup.

Setup writes the upgrade intent before retiring the old service. The replacement
service retries that intent independently of ordinary routing recovery. It
atomically replaces the intent with a completion receipt after routing and its
Windows settings are ready. Setup acknowledges only its own transaction and
service version. An interrupted attempt retains its intent and last error.
The handoff distinguishes a pending boot start from an established session.
Only a pending boot start remains conditional on the current startup preference.

Pool-managed Loopback changes journal the affected package families before the
native write. Recovery checks those packages individually so unrelated changes
cannot discard Wayrill's ownership. The full Windows list is still checked before
each write. If a package's attributes conflict with the pending change, Wayrill
preserves the native exception and reports the conflict. Uninstall waits for
the service to drain its Loopback work and releases verified Pool ownership
before deleting the worker or its journal.

## Cleanup contract

`Cleanup` collects results of independent retirement steps. Every step runs;
the first error keeps its API code and subsequent failures retain their named
causes. This contract is used for coordinator, TUN, capture, Windows assignments
and rollback cleanup. It does not parallelize native mutations or continue past
an ownership prerequisite: shared handback still precedes disabling its adapter.

Explicit Stop is the accountable cleanup path and returns failures. `Drop` is
only a final best-effort safety net. Durable recovery journals are removed only
after successful restoration or explicit acknowledgement of external changes.
Telemetry persistence/read failure remains independent of routing health.
Missing sharing hardware remains a recoverable status error; it cannot prevent
the service from exposing its recovery API. Interrupted Stop persistence retains
the exact handback intent for retry before native retirement.

A confirmed dead ICS keeper cannot acknowledge preparation or Stop. Retirement
then acquires the existing adapter/mutation locks and reconciles the durable
sharing journal in the coordinator. A live keeper with a transport failure still
blocks that handoff: a lost reply is not proof that its native mutation ended.
This distinction applies to preparation as well as the final Stop, so a dead
helper does not leave the host packet worker running or block every later Start.

The keeper uses one typed, request-correlated completion contract for every
command: native observation plus success/error outcome. Progress is a separate
frame and cannot acknowledge a mutation. Observation, command outcome and process
exit are independent: a failed command publishes the actual retained resources;
a lost/invalid response preserves the last identity and explicitly reports an
uncertain recovery outcome. Only a correlated completion clears uncertainty.
Stop/Keep must additionally observe keeper exit before releasing its client.
Confirmed process death permits guarded journal recovery, never an assumption
that Windows restoration succeeded. Error observations do not drain routing logs.

Repair permission belongs to each resource. A stopped, exclusively available
owned host slot can be explicitly removed even while an independent sharing
recovery is pending. The shared slot remains protected until its keeper and
sharing recovery retire. UI availability and service mutations use the same
resource decision; mutation still verifies the exact installation identity,
protected device token and recorded/observed GUIDs against native sharing. An
aggregate failed/stopped label is never ownership proof.

## Adding another runtime component

1. Put its live resources and durable ownership journal in one manager.
2. Define health/readiness checks and an idempotent explicit retirement method.
3. Choose its retention policy in the existing retirement model.
4. Retain old authority in `PreviousRuntime` if activation rollback needs it.
5. Add its independent cleanup result to `Cleanup`; do not discard it or return
   early before unrelated cleanup runs.
6. Test validation rejection, partial start, post-readiness failure, explicit Stop,
   unexpected exit and service restart. Include actual Windows restoration tests.

Keep asynchronous telemetry generation/epoch checks and bounded startup/network
reconnect scheduling in their existing owners. This model does not introduce a
general event bus, plugin registry, arbitrary transition callbacks or a second
background recovery scheduler.

## Unattended recovery supervisor

The product requirement is [long unattended operation](reliability.md). The
protected `routing-intent.json` preserves desired Running/Stopped state across
desktop closure, worker/core death, coordinator replacement and Windows restart.
It is independent of a process handle and does not contain graph credentials.
An unavailable or invalid intent remains visible; it cannot authorize routing.

The existing serialized kernel owns the sole activation retry schedule. Boot
resumption, runtime faults and failed network reconnects converge on the same
authenticated profile/checkpoint and ownership-checked activation transaction.
Retries back off to at most one per minute and have no total expiry. Thirty seconds
of continuous component health resets crash-loop backoff. Native notifications
still detect/settle link changes; they no longer own a second retry timer.

On Windows resume, the service advances any pending routing retry and makes an
active TUN uplink settle again, even if Windows restored the same addresses and
routes. It uses the usual guarded reconnect. Pool defers refreshing while
routing is recovering, then checks again without waiting for its regular interval.

An explicit Stop cancels durable Running intent before cleanup. The saved boot
auto-start preference can start a new run at the next Windows boot, even after a
previous-session Stop; it cannot re-arm Stop on a same-session service restart.
A new run started by that preference remains a pending boot start until its
first usable activation. Turning off the preference cancels that pending
start. An established run retains its recovery intent through later faults
and service restarts.
Failed cleanup can retry toward Stopped without starting a core. A failed intent write is retried
alongside retirement, so successful native cleanup cannot leave a saved Running
intent that would reactivate routing on the next service restart.
The supervisor owns this persistence retry for every Stop caller. Applying a
stopped profile cancels intent before committing the profile, so failure to save
the cancellation leaves the persisted and in-memory profile unchanged.
Windows pre-shutdown suspends sharing and parks capture, but retains owned proxy/environment/WinHTTP
assignments and Running intent for resumption; unexpected coordinator failure
preserves intent and owned assignments for SCM restart. Deliberately disabled
sharing, invalid ownership and integrity failures cannot be bypassed by retries.

The keeper admits one outstanding command. After timeout/lost response, later
attempts observe that command's correlated completion or confirmed process death
before submitting another mutation. Native liveness/progress never constitutes
completion. API status separates desired state, current recovery phase, attempts,
next attempt and last cause; an open desktop is not required.

## Native ICS progress

Native sharing operations run on an owned STA thread. The inherited worker pipe
streams typed, request-correlated observations while Windows is checking,
enabling/disabling sharing, restoring private gateway services, waiting for
private adapter IP/DHCP readiness, and verifying the resulting checkpoint.
Windows COM exposes no fractional completion or reliable cancellation; a report
that the call is still running is liveness, not proof of forward progress.

There is no total native completion deadline. Private adapter readiness is
observed until its expected state is stable; the previous four-second failure
window has been removed. Ownership guards still reject definite foreign changes.
Reports renew inactivity waits through the contained worker, sharing keeper and
public service IPC. Short write/silence bounds remain. Matching command reports
and explicitly typed keeper maintenance reports renew them; neither acknowledges
success. Maintenance uses reserved ID zero on the private keeper pipe, while only
a completion matching the outstanding request can commit its observed outcome.
The keeper response queue is bounded and preserves completions under backpressure.

Scoped observers send a bounded latest-value response channel and lightweight
`runtime.activity` events without borrowing the kernel again. The UI shows the
observed phase and elapsed time, using an indeterminate bar during native work.
Later lifecycle snapshots clear the transient detail. Reporting does not control
routing; losing a public client does not replay or cancel the native mutation.

An observer failure in the leaf drains the owned native thread before returning.
Transport loss/process death is an uncertain outcome: retain the durable pending
mutation and reconcile observed roles/checkpoints before any recovery mutation.
Never initiate overlapping rollback merely because Windows is taking a long time.

## Sharing intent

An explicit Stop restores native ICS only while sharing remains enabled. Disabling
ICS TUN and applying, removing an active ICS TUN node, or pressing Stop with a
disabled ICS TUN draft turns sharing off and retains the confirmed adapter pair.
A strict subtraction of the active owned Windows sharing roles is also treated as
sharing-off intent; foreign pairs, mappings and private configuration edits remain
conflicts and are preserved. Missing adapters during boot are not a user disable.
The off intent is protected persistent state and survives service restarts. Automatic
boot routing cannot override it; manual Start/Apply re-enables sharing. An explicit
Windows disable of the owned ICS adapter is also respected; activation re-enables
only its verified owned device.

Enabling ICS TUN reuses the remembered pair without first enabling native ICS, and
re-arms native handback for the next explicit Stop. Apply/Restart retains compatible
network ownership; a cold replacement suspends sharing without enabling native ICS.
A failed activation restores the previous profile and its sharing intent. IPv6
client advertisements and owned leases are released when sharing is disabled;
remembered uplink forwarding is restored on native handback after re-enabling.

`core.stop` accepts optional `disableSharing: true` so Stop can honor a disabled
canvas node even when the draft has not been applied. An applied disabled ICS node
is represented by `capture.sharingDisabled: true`, mutually exclusive with active
`tunSharing`. This is coordinator metadata, never an Xray configuration field.

Native IPv4/IPv6 interface and address notifications invalidate idle ICS snapshots.
Callbacks only increment a static generation counter; the serialized manager
coalesces bursts and inspects the actual COM sharing roles. One inspection at a
time and a two-second minimum spacing prevent notification storms from starting
helper processes repeatedly. A change during an inspection requests one follow-up
snapshot. A ten-second periodic reconciliation remains, because an ICS role edit
is not guaranteed to emit an IP notification. An uplink loss is never by itself
sharing-off intent. Registrations are canceled on manager retirement, outside
callbacks; callback state outlives the process's managers.

Before closing any Wintun adapter, retirement acknowledges an owned ICS device
that Windows PnP disabled. It persists sharing-off intent, reactivates only the
verified owned devnode, and parks the interface administratively down. This
prevents Wintun's orphan maintenance from deleting the retained device, without
re-enabling sharing. The same prerequisite protects the host TUN before worker closure and runs
before startup rehydration and adapter acquisition; foreign devices remain
untouched.

Boot sharing recovery retries only missing-network conditions. A definite Windows
COM failure, invalid ownership record or conflict ends automatic retries and
retains its journal and error for guarded recovery. Progress is never treated as
success, and a still-armed boot window does not authorize repeatedly replaying a
failed native sharing mutation.


## Outbound updates

Changed outbound definitions use the common guarded activation/recovery
transaction, including subscription changes and replacement in the graph.
Candidate configuration is validated before disturbing the current runtime.
Compatible TUN/ICS adapters, sharing ownership and Windows proxy assignments
remain held across runtime replacement. Failure restores the previous profile;
unfinished recovery retains its checkpoint and Running intent.

Only eligible rule changes use the upstream RoutingService without a core
restart. See [Apply plans](lifecycle.md).

## Pool delivery recovery

The subscriber commits a prepared Pool delivery only after verifying its applied
graph and configuration. While that proof is unavailable, regular subscription
maintenance can continue. Recovery replaces only the verified Pool's Stash
groups if the library changed in the meantime. Disconnect clears the pending
delivery and leaves routing recovery to the service.

The publisher records a delivery's previous and intended file state in its
protected settings before publishing or withdrawing it. Reopening the publisher
verifies the file before updating the displayed status. It can finish a pending
withdrawal when the original file still matches and leaves externally changed
files for the operator to review.
Invitation rotation records the replacement key before withdrawing the old
delivery. Recovery finishes that withdrawal and adopts the saved replacement key.

## Desktop command and diagnostic receipts

The desktop reserves a single-use ticket before submitting a routing mutation.
It checks that receipt if the command reply is lost. A check that finds an
unused ticket closes it, so a delayed pipe request cannot execute after the
desktop has reported it unsubmitted. Stop supersedes older tickets that have
yet to enter the routing controller. Receipts are scoped to the service
instance, and the desktop never replays an uncertain mutation across a restart.

Routing Playground and DNS diagnostics reserve a ticket before starting their
isolated core. A ticket can be checked or cancelled even when the start reply
is lost. Early cancellation prevents a queued diagnostic from launching. A
launched diagnostic retains its admission slot until its worker has exited.

## Keeper channel failure and cooperative drain

Host capture is administratively parked while retaining its Wintun handle and
exclusive slot lease before asking the ICS keeper to prepare retirement. If its
response channel is lost, close the request channel and stop accepting replies;
EOF asks the existing owner to drain its in-flight operation, never to cancel or
replay it. Closing the response receiver bounds queued progress during recovery.

The keeper accepts a read-only proof that host capture is already Down/absent;
it must not acquire the same exclusive host lease held by the waiting parent.
Wintun handles remain live until the keeper is prepared or confirmed exited.
A failed EOF retirement can leave a read-only guardian alive; the coordinator
may reconcile its guarded journal only after acquiring the existing keeper/native
mutation locks. It does not kill or supersede an in-flight Windows operation.
Emergency EOF suspends sharing behind the persistent boundary; it cannot grant
native handback.

Incomplete retirement remains an explicit pending transition. The sole supervisor
finishes it before checking whether another activation is permitted, including
when sharing was disabled. Ordinary preflight does the same before selecting a
new plan. Pending retirement is never eligible for healthy network reuse.

## Maintenance admission

The kernel remains the only routing-mutation authority. Service request dispatch
acquires a scoped maintenance-admission reservation before taking its mutex for
competing commands. The maintenance actor owns one cancellable background
reservation; an admitted foreground request cancels/drains it first, without
holding the kernel. Public outbound-test jobs retain their reservation until
completion, including exceptional completion. Library parsing/saves have their
own serialized actor lane and do not own Windows settings or runtime resources.

Reservation lifetime follows executing work rather than a client's connection or
a wall-clock lease. After a candidate enters the existing activation transaction,
its checkpoint/readiness/inverse completes before yielding. Stop therefore cannot
race a late background commit. Service shutdown cancels admission waits and drains
owned work. No frontend pause timer, second activation journal or second retry
supervisor participates in this ordering. See SUBSCRIPTION-MAINTENANCE.md.
