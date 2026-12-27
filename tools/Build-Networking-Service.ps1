param([switch]$SkipTests,[string]$OutputDirectory,[string]$CurlPath)
$ErrorActionPreference='Stop'
if ($PSVersionTable.PSVersion.Major -lt 7) { throw 'Use PowerShell 7 for the build scripts.' }
$taskProject=Split-Path $PSScriptRoot -Parent
$taskCacheRoot=Join-Path $taskProject '.tools'
$CurlPath=& (Join-Path $PSScriptRoot 'Get-Curl.ps1') -Path $CurlPath
. (Join-Path $PSScriptRoot 'Enter-BuildEnvironment.ps1')
. (Join-Path $PSScriptRoot 'ComponentCache.ps1')
& node (Join-Path $PSScriptRoot 'Check-CoreDefaults.mjs')
if ($LASTEXITCODE -ne 0) { throw 'Embedded Xray defaults audit is stale.' }
$taskService=Join-Path $taskProject 'service'
$taskDependencies=Get-Content -LiteralPath (Join-Path $taskService 'dependencies.json') -Raw | ConvertFrom-Json
$taskVersion=(Get-Content -LiteralPath (Join-Path $taskProject 'package.json') -Raw | ConvertFrom-Json).version
$taskServiceVersion=[regex]::Match([IO.File]::ReadAllText((Join-Path $taskService 'Cargo.toml')), '(?ms)^\[workspace\.package\]\s*.*?^version\s*=\s*"([^"\r\n]+)"').Groups[1].Value
if (-not $taskServiceVersion) { throw 'Service workspace version missing.' }
if (-not $OutputDirectory) { $OutputDirectory=Join-Path $taskCacheRoot 'installer-service' }
$taskFinalOutput=[IO.Path]::GetFullPath($OutputDirectory).TrimEnd('\')
$taskOutputParent=Split-Path $taskFinalOutput -Parent
if (-not $taskOutputParent -or $taskFinalOutput -eq [IO.Path]::GetFullPath($taskProject).TrimEnd('\') -or $taskFinalOutput -eq [IO.Path]::GetFullPath($PSScriptRoot).TrimEnd('\')) { throw 'Choose a dedicated service package directory.' }
# Replace only an empty directory or a package produced by this build. Unknown
# files and reparse points must never be removed as part of a rebuild.
if (Test-Path -LiteralPath $taskFinalOutput) {
    if ((Get-Item -LiteralPath $taskFinalOutput -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Package output is a reparse point.' }
    $taskExistingFiles=@(Get-ChildItem -LiteralPath $taskFinalOutput -Recurse -Force)
    if (@($taskExistingFiles | Where-Object { $_.Attributes -band [IO.FileAttributes]::ReparsePoint }).Count) { throw 'Package output contains a reparse point.' }
    $taskPreviousManifest=Join-Path $taskFinalOutput 'manifest.json'
    $taskOwnedFiles=@('manifest.json')
    if (Test-Path -LiteralPath $taskPreviousManifest) {
        $taskPreviousPackage=Get-Content -LiteralPath $taskPreviousManifest -Raw | ConvertFrom-Json
        if ($taskPreviousPackage.apiVersion -ne 1 -or -not $taskPreviousPackage.serviceVersion) { throw 'Output is not a Wayrill service package.' }
        $taskOwnedFiles+=@($taskPreviousPackage.files | ForEach-Object { $_.path.Replace('/','\') })
    }
    foreach ($taskFile in $taskExistingFiles | Where-Object { -not $_.PSIsContainer }) {
        if ($taskFile.FullName.Substring($taskFinalOutput.Length+1) -notin $taskOwnedFiles) { throw "Output contains an unowned file: $($taskFile.Name). Preserve it before rebuilding." }
    }
}
New-Item -ItemType Directory -Path $taskOutputParent -Force | Out-Null
$taskStageId=[Guid]::NewGuid().ToString('N')
$taskStage=Join-Path $taskOutputParent ('.wayrill-package-'+$taskStageId)
$taskOldPackage=Join-Path $taskOutputParent ('.wayrill-package-old-'+$taskStageId)
function Remove-PackageStage([string]$Path) {
    $taskResolvedStage=[IO.Path]::GetFullPath($Path)
    if ((Split-Path $taskResolvedStage -Parent) -ne $taskOutputParent -or (Split-Path $taskResolvedStage -Leaf) -notin @(('.wayrill-package-'+$taskStageId),('.wayrill-package-old-'+$taskStageId))) { throw 'Unsafe package staging cleanup path.' }
    if (Test-Path -LiteralPath $taskResolvedStage) {
        if ((Get-Item -LiteralPath $taskResolvedStage -Force).Attributes -band [IO.FileAttributes]::ReparsePoint -or @(Get-ChildItem -LiteralPath $taskResolvedStage -Recurse -Force | Where-Object { $_.Attributes -band [IO.FileAttributes]::ReparsePoint }).Count) { throw 'Staging cleanup found a reparse point.' }
        Remove-Item -LiteralPath $taskResolvedStage -Recurse -Force
    }
}
$OutputDirectory=$taskStage
New-Item -ItemType Directory -Path $OutputDirectory -Force | Out-Null
try {
$taskCaptureInputs = @('tools/Build-Capture.ps1','tools/Check-Native.ps1','tools/Check-Clippy.ps1','service/capture')
$taskCaptureKey = Get-NativeBuildKey $taskCaptureInputs
$taskCaptureFiles = @((Join-Path $taskFinalOutput 'attribution'), (Join-Path $taskFinalOutput 'attribution-source.zip'))
$taskCaptureOutputs = $taskCaptureFiles + (Join-Path $taskService 'daemon/src/attribution-manifest.json')
if ($SkipTests -and (Test-ComponentReceipt Capture $taskCaptureKey $taskCaptureOutputs)) {
    & (Join-Path $PSScriptRoot 'Check-Native.ps1') -Component capture -SkipTests
    Write-Host 'Reusing verified attribution worker and corresponding sources.'
    Copy-Item -LiteralPath $taskCaptureFiles -Destination $OutputDirectory -Recurse
} else {
    & (Join-Path $PSScriptRoot 'Build-Capture.ps1') -SkipTests:$SkipTests -OutputDirectory (Join-Path $OutputDirectory 'attribution')
}
if ($taskCaptureKey -ne (Get-NativeBuildKey $taskCaptureInputs)) { throw 'Attribution inputs changed during the build. Retry.' }
& (Join-Path $PSScriptRoot 'Build-Timezone.ps1') -OutputDirectory (Join-Path $OutputDirectory 'timezone') -CurlPath $CurlPath
$taskCoreKey = Get-CoreBuildKey
$taskCores = @((Join-Path $taskFinalOutput 'xray'), (Join-Path $taskFinalOutput 'tun-core'))
# Full checks and CodeQL still assemble the pinned sources and run Go.
# Reuse only the previous local package on a fast build. Refresh DATs below.
if ($SkipTests -and (Test-ComponentReceipt Cores $taskCoreKey $taskCores) -and (Test-CorePayload $taskCores $taskDependencies)) {
    Write-Host 'Reusing verified Xray and TUN packages.'
    Copy-Item -LiteralPath $taskCores -Destination $OutputDirectory -Recurse
} else {
    & (Join-Path $PSScriptRoot "Build-XrayCores.ps1") -SkipTests:$SkipTests -CurlPath $CurlPath -TunOutputDirectory (Join-Path $OutputDirectory "tun-core") -MainOutputDirectory (Join-Path $OutputDirectory "xray")
}
if ($taskCoreKey -ne (Get-CoreBuildKey)) { throw 'Core inputs changed during the build. Retry.' }
& (Join-Path $PSScriptRoot 'Check-Native.ps1') -Component service -SkipTests:$SkipTests -CurlPath $CurlPath
$taskPreviousRustFlags=$env:RUSTFLAGS
try {
    $env:RUSTFLAGS=($env:RUSTFLAGS+' -C target-feature=+crt-static').Trim()
    & cargo build --manifest-path (Join-Path $taskService 'Cargo.toml') --workspace --release --locked --target x86_64-pc-windows-msvc
    if ($LASTEXITCODE -ne 0) { throw 'Service release build failed' }
} finally { $env:RUSTFLAGS=$taskPreviousRustFlags }
Copy-Item -LiteralPath (Join-Path $env:CARGO_TARGET_DIR 'x86_64-pc-windows-msvc\release\wayrill-service.exe'),(Join-Path $env:CARGO_TARGET_DIR 'x86_64-pc-windows-msvc\release\wayrillctl.exe') -Destination $OutputDirectory -Force
Copy-Item -LiteralPath (Join-Path $env:CARGO_TARGET_DIR 'x86_64-pc-windows-msvc\release\wayrill-companion.exe') -Destination $OutputDirectory -Force
New-Item -ItemType Directory -Path (Join-Path $OutputDirectory 'companion-extension') -Force | Out-Null
& node (Join-Path $PSScriptRoot 'Build-CompanionExtension.mjs') --browser chromium --output (Join-Path $OutputDirectory 'companion-extension')
if ($LASTEXITCODE) { throw 'Chromium extension packaging failed.' }
& (Join-Path $PSScriptRoot 'Copy-FirefoxCompanion.ps1') -Destination (Join-Path $OutputDirectory 'companion-firefox.xpi')
if ((Get-FileHash -LiteralPath (Join-Path $OutputDirectory 'xray\xray.exe')).Hash -ne $taskDependencies.xray.executableSha256) { throw 'Patched Xray executable SHA-256 mismatch.' }
& (Join-Path $PSScriptRoot 'Get-ResourceAssets.ps1') -CurlPath $CurlPath
foreach($taskResource in $taskDependencies.resourceData.files) {
    $taskResourceFile=Join-Path (Join-Path $taskService 'resource-assets') $taskResource.path
    Copy-Item -LiteralPath $taskResourceFile -Destination (Join-Path $OutputDirectory 'xray') -Force
}
$taskRoutingNotices=Join-Path $OutputDirectory 'routing-assets'
New-Item -ItemType Directory -Path $taskRoutingNotices -Force | Out-Null
Get-ChildItem -LiteralPath (Join-Path $taskService 'routing-assets') -File -Filter '*LICENSE' | Copy-Item -Destination $taskRoutingNotices
Copy-Item -LiteralPath (Join-Path $taskService 'scripts'),(Join-Path $taskService 'THIRD-PARTY-NOTICES.md'),(Join-Path $taskService 'dependencies.json') -Destination $OutputDirectory -Recurse -Force
$taskNoticePath=Join-Path $OutputDirectory 'THIRD-PARTY-NOTICES.md'
$taskNotice=[IO.File]::ReadAllText($taskNoticePath).Replace('](../docs/','](docs/')
[IO.File]::WriteAllText($taskNoticePath,$taskNotice,[Text.UTF8Encoding]::new($false))
Copy-Item -LiteralPath (Join-Path $taskService 'limits.json'),(Join-Path $taskService 'api.schema.json') -Destination $OutputDirectory -Force
Copy-Item -LiteralPath (Join-Path $taskProject 'LICENSE') -Destination $OutputDirectory -Force
New-Item -ItemType Directory -Path (Join-Path $OutputDirectory 'docs') -Force | Out-Null
foreach($taskDoc in Get-ChildItem -LiteralPath (Join-Path $taskProject 'docs') -File -Recurse | Where-Object Extension -in '.md','.json') {
    $taskDocRelative=[IO.Path]::GetRelativePath((Join-Path $taskProject 'docs'),$taskDoc.FullName)
    $taskDocDestination=Join-Path (Join-Path $OutputDirectory 'docs') $taskDocRelative
    New-Item -ItemType Directory -Path (Split-Path $taskDocDestination -Parent) -Force | Out-Null
    if ($taskDoc.Extension -eq '.md') {
        # Keep handbook links local. The source tree is absent from an installed copy.
        $markdown = [IO.File]::ReadAllText($taskDoc.FullName)
        $markdown = [regex]::Replace($markdown, '\]\(\.\./\.\./([\w./-]+)\)', {
            param($link)
            $relative = $link.Groups[1].Value
            $kind = if ([IO.Path]::HasExtension($relative)) { 'blob' } else { 'tree' }
            "](https://github.com/eliotcougar/Wayrill/$kind/main/$relative)"
        })
        [IO.File]::WriteAllText($taskDocDestination, $markdown, [Text.UTF8Encoding]::new($false))
    } else {
        Copy-Item -LiteralPath $taskDoc.FullName -Destination $taskDocDestination -Force
    }
}
$taskFiles=@(Get-ChildItem -LiteralPath $OutputDirectory -Recurse -File | Where-Object FullName -ne ([IO.Path]::GetFullPath((Join-Path $OutputDirectory 'manifest.json'))) | ForEach-Object { [ordered]@{path=$_.FullName.Substring([IO.Path]::GetFullPath($OutputDirectory).TrimEnd('\').Length+1);bytes=$_.Length;sha256=(Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash} })
[ordered]@{serviceVersion=$taskServiceVersion;frontendVersion=$taskVersion;apiVersion=1;dependencies=$taskDependencies;files=$taskFiles} | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath (Join-Path $OutputDirectory 'manifest.json') -Encoding utf8
if (Test-Path -LiteralPath $taskFinalOutput) { Move-Item -LiteralPath $taskFinalOutput -Destination $taskOldPackage }
try { Move-Item -LiteralPath $taskStage -Destination $taskFinalOutput }
catch {
    if (Test-Path -LiteralPath $taskOldPackage) { Move-Item -LiteralPath $taskOldPackage -Destination $taskFinalOutput }
    throw
}
Remove-PackageStage $taskOldPackage
Save-ComponentReceipt Capture $taskCaptureKey $taskCaptureOutputs
Save-ComponentReceipt Cores $taskCoreKey $taskCores
Write-Host "Service package: $taskFinalOutput"
} finally { Remove-PackageStage $taskStage }
