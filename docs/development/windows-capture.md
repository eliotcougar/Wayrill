# Windows traffic capture

An owner is a particular process generation. A PID can already have been reused
when an asynchronous lookup finishes. Treat service membership, cached package
identity and ancestry as evidence for that generation only.

A complete process snapshot can repair dropped events. An incomplete snapshot
cannot prove absence. Exercise short-lived parents, service restarts and
processes that outlive a Wayrill upgrade when changing the
[observer](../../service/capture/src) or [consumer](../../service/daemon/src/capture.rs).

## Explicit TUN ambiguity policy

A fresh observation with multiple possible owners is different from stale,
missing or unauthenticated evidence. Only the former is eligible for an
explicit ambiguity route. Never guess a candidate. Check each downstream
filter independently. See [ambiguity tests](../../src/graph/tunAmbiguity.test.ts)
and [Windows capture settings](../guide/capture.md).
