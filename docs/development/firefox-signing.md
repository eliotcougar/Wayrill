# Firefox Companion signing

Build from the exact source intended for Mozilla. Use the same Gecko ID for
updates. Keep the signing account and credentials outside the checkout.

## Build and validate

From the repository root with the normal Node prerequisites:

```powershell
npm ci
npm run check
npm run test:companion
node tools/Build-CompanionExtension.mjs --browser firefox
npx --yes --package=web-ext@10.8.0 web-ext lint --source-dir .tools/companion-extensions/firefox --warnings-as-errors
npx --yes --package=web-ext@10.8.0 web-ext build --source-dir .tools/companion-extensions/firefox --artifacts-dir .tools/firefox-artifacts
```

Submit the generated ZIP to [Developer Hub](https://addons.mozilla.org/developers/)
using **On your own** for desktop Firefox. The manifest belongs at the archive
root. For source review, provide the readable Companion files, generator,
license and reproduction command. Exclude the Windows installer and test data.

Explain the native messaging requirement and the browsing activity declaration.
Review the [privacy text](../guide/companion-privacy.md) against actual data
flows, including optional exit lookups.


The small signed redistributable is committed at `extensions/signed/firefox.xpi`,
with its signing provenance and SHA-256 in `extensions/signed/firefox.json`.
Builds use this copy without depending on AMO download access or credentials.
Replace both files after signing an update. Verify the signed contents against
the exact generated source submitted to Mozilla before committing the new pin:

```powershell
pwsh -NoProfile -File tools/Copy-FirefoxCompanion.ps1 -SourceDirectory .tools/companion-extensions/firefox -Destination .tools/firefox-artifacts/companion-firefox.xpi
```

## Installed verification

In a disposable guest, check the signed XPI with the desktop open and with only
the service running. Try a real request, **Add to rule**, and a timezone change
followed by a full Firefox restart. Repeat with **Off**. Verify that closing
Firefox leaves the desktop alive and that registration repair preserves existing
Chromium IDs and unrelated native hosts.
