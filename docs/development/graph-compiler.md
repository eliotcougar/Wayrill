# Ordered routing paths

A graph can express more than a flat Xray rule array. Preserve supported routing
behavior across import and export. Layout and branch names cannot generally be
recovered from native JSON.

Consider a parent that sends HTTPS into a domain filter. When the domain misses,
the child's fallback must still own that HTTPS connection. Continuing at the
next parent rule could bypass the child's restrictions. Reject a conjunction
that cannot be represented safely.

Compare [predicate cases](../../src/graph/routingPaths.test.ts) with
[real router decisions](../../src/graph/routingPaths.integration.test.ts).
Test an IP retry with a DNS miss as well as a successful lookup. A DNS preference
has its own fallback semantics. Sending a listener's port 53 traffic to a DNS
handler cannot capture requests that never reach that listener.
