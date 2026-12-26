# Updating embedded defaults

Use the reviewed **main** source tree before TUN-only changes. Check changes in
builders, platform behavior and dependency defaults even if a field's Go type
has stayed the same. An omitted imported field may follow the core while a new
node inherits a workspace preset. Compare both, including explicit false and zero.

Review the [audit](../../tools/core-defaults-audit.json) and generated field
names against that source. Regenerate with the project's Python interpreter.

```powershell
$XraySource = 'C:\path\to\audited-main-Xray-source'
python tools/Generate-CoreDefaults.py --source $XraySource
python tools/Generate-CoreDefaults.py --source $XraySource --check
$env:WAYRILL_XRAY_SOURCE = $XraySource
npm run check:core-defaults
```

The [guard](../../tools/Check-CoreDefaults.mjs) detects drift. It cannot tell
whether a new sentinel changes the effective behavior. Verify those cases with
the [built core](testing.md#core-integration).
