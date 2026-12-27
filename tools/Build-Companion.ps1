param([string]$OutputDirectory, [switch]$SkipChecks)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'Enter-BuildEnvironment.ps1')
if (-not $OutputDirectory) { $OutputDirectory = Join-Path $taskProject '.tools/companion' }
$taskOutput = [IO.Path]::GetFullPath($OutputDirectory)
if (-not $SkipChecks) {
    Push-Location $taskProject
    try {
        & npm run check:companion
        if ($LASTEXITCODE) { throw 'Companion type check failed.' }
        & npm run test:companion
        if ($LASTEXITCODE) { throw 'Companion browser contracts failed.' }
        & (Join-Path $PSScriptRoot 'Check-Native.ps1') -Component service
    } finally { Pop-Location }
}
$taskPreviousFlags = $env:RUSTFLAGS
try {
    $env:RUSTFLAGS = ($env:RUSTFLAGS + ' -C target-feature=+crt-static').Trim()
    & cargo build --manifest-path (Join-Path $taskProject 'service/Cargo.toml') --locked --release -p wayrill-companion
    if ($LASTEXITCODE) { throw 'Companion host build failed.' }
} finally { $env:RUSTFLAGS = $taskPreviousFlags }
$taskExtension = Join-Path $taskOutput 'extension'
New-Item -ItemType Directory -Path $taskExtension -Force | Out-Null
& node (Join-Path $PSScriptRoot 'Build-CompanionExtension.mjs') --browser chromium --output $taskExtension
if ($LASTEXITCODE) { throw 'Chromium extension packaging failed.' }
& node (Join-Path $PSScriptRoot 'Build-CompanionExtension.mjs') --browser firefox --output (Join-Path $taskOutput 'firefox-extension')
if ($LASTEXITCODE) { throw 'Firefox extension packaging failed.' }
& (Join-Path $PSScriptRoot 'Copy-FirefoxCompanion.ps1') -Destination (Join-Path $taskOutput 'companion-firefox.xpi')
Copy-Item -LiteralPath (Join-Path $env:CARGO_TARGET_DIR 'release/wayrill-companion.exe') -Destination $taskOutput -Force
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'Register-Companion.ps1') -Destination $taskOutput -Force
Copy-Item -LiteralPath (Join-Path $taskProject 'service/scripts/Companion-Setup.ps1') -Destination $taskOutput -Force
$taskVersion = (Get-Content -LiteralPath (Join-Path $taskExtension 'manifest.json') -Raw | ConvertFrom-Json).version
$taskReadme = @'
# Wayrill Companion preview

Requires Windows and a matching Wayrill build that supports `companion.routes`.
This package does not install or upgrade the Wayrill networking service.

The installed app includes these files. Prefer Tools > Browser Companion to
enable/repair or disconnect the shared native bridge and open the extension manager.

Standalone setup:
Firefox: install `companion-firefox.xpi` through about:addons. The `firefox-extension`
folder may contain newer development source for temporary loading via about:debugging.
Native bridge registration below is
shared by Firefox and Chromium. Data stays local; Firefox's browsingActivity
declaration covers destination hostnames sent to the local Wayrill app.

1. Open chrome://extensions, edge://extensions or opera://extensions and enable Developer mode.
2. Choose Load unpacked and select this package's `extension` folder.
3. From this package folder, run Windows PowerShell:

   powershell -NoProfile -ExecutionPolicy Bypass -File ./Register-Companion.ps1

   Firefox, Edge, Chrome, Opera, Chromium and compatible browsers share this connection.
   Registration is for the current
   Windows user only, with host manifests under LocalAppData\Wayrill\Companion.
   Setup pins portable executables in the protected LocalAppData runtime.
   A protected Program Files installation stays registered in place.
   For the installed host, pass -HostPath "C:\Program Files\Wayrill\Service\wayrill-companion.exe".
   Extension IDs remain stable across package paths. Repair registration after
   updating a portable host.
4. Start routing the browser through the matching Wayrill service, reload a
   webpage, and click the Companion toolbar button.

The popup applies to the current tab. Expand a domain for request types/counts
and last known Wayrill routes, including Block. Wayrill excludes shared clients
and uses browser ownership when available. The current Chromium popup marks
destination-only matches as Approximate and retained routes as Earlier.
Tabs can share connections, so a route cannot prove which request used it.
They remain available in bounded per-domain service memory until eviction or restart.
The current source shows domains seen in the last hour and since the service started.
Unknown does not mean Direct. Cache/coalescing or IP-only logs can prevent matches.
IPIfNonMatch implicit defaults and native script routers have no inferred route
observations; explicit IPIfNonMatch rule matches remain observable.

Expand a hostname and choose Add to rule to open Wayrill's desktop editor,
including when only its service is running. Choose a traffic filter and rule,
an exact/domain/contains/custom entry, or find matching installed GeoSite groups.
Additions are saved to the draft; Apply activates them. Synced rules retain the
addition as a local override. The browser never edits or activates routing itself.

The popup sends hosts and, in Chromium, destination ports and request times to
Wayrill locally. URL paths, queries, headers and bodies are excluded. No analytics
or external uploads. Incognito is disabled.

To disconnect all browsers, use the current script with -Unregister. No older
script, binary, package path or extension ID is required. Remove the
unpacked extension in the browser. Neither operation stops Wayrill routing.
See docs/guide/browser-companion.md in the matching source checkout for details.
'@
$taskReadme = $taskReadme.Replace('# Wayrill Companion preview',('# Wayrill Companion '+$taskVersion+' preview'))
[IO.File]::WriteAllText((Join-Path $taskOutput 'README.md'), $taskReadme, [Text.UTF8Encoding]::new($false))
Copy-Item -LiteralPath (Join-Path $taskProject 'LICENSE') -Destination $taskOutput -Force
Write-Host "Companion package: $taskOutput"
Write-Host 'Use Tools > Browser Companion in Wayrill, or load this folder unpacked and run the packaged Register-Companion.ps1. No copied ID is needed.'
