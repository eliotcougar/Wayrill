# Upgrading the embedded Xray cores

Start with `npm run xray:inventory` and the [reasons for the changes](xray-customizations.md).
Compare each local fix with the new upstream behavior and its regression case
before dropping a patch. Prefer a [public control mechanism](xray-control.md)
when it has the same semantics.

Check the shared tree before reviewing TUN-only additions. Some Windows patches
depend on checkout conversion and others preserve exact bytes. A seemingly
harmless line-ending edit can change an applied patch. For a packaging-only
change compare relative paths and file bytes in both assembled trees and both
executable hashes before changing any pin.

Review [core defaults](core-defaults.md), run [core acceptance](testing.md#core-integration)
and verify [corresponding sources](releasing.md). Test adapter and attribution
changes in an isolated Windows guest, including loss of a reader while both
host and shared traffic are active.

A separate Go extension module was considered for socket hooks and FakeDNS.
It would still require a custom executable and leave the native cancellation,
allocator and TUN changes in place. Revisit that split only if it removes a
maintenance boundary.
