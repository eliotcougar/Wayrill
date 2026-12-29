param([switch]$SkipTests,[switch]$BuildOnly,[string]$CurlPath,[Parameter(Mandatory)][string]$TunOutputDirectory,[Parameter(Mandatory)][string]$MainOutputDirectory)
$ErrorActionPreference='Stop'
$taskProject=Split-Path $PSScriptRoot -Parent
$taskCacheRoot=Join-Path $taskProject '.tools'
$TunOutputDirectory=$ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($TunOutputDirectory)
$MainOutputDirectory=$ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($MainOutputDirectory)
function Invoke-MaintainedCoreTests([string]$Source, [string[]]$Files, [hashtable]$Controls = @{}) {
    # Discover cases from the extension's maintained test files. Do not make an
    # app build depend on unrelated vendor timing/throughput assertions.
    $taskNames=@($Controls.Keys)+@(foreach($taskFile in $Files) {
        foreach($taskMatch in [regex]::Matches([IO.File]::ReadAllText($taskFile), '(?m)^func ((?:Test|Fuzz)[A-Za-z0-9_]+)\(')) {
            $taskMatch.Groups[1].Value
        }
    }) | Sort-Object -Unique
    if(-not $taskNames){throw 'No maintained Xray regression tests were discovered.'}
    $taskPackages=@(@($Controls.Values)+@($Files | ForEach-Object {
        './'+[IO.Path]::GetRelativePath($Source,(Split-Path $_ -Parent)).Replace('\','/')
    }) | Sort-Object -Unique)
    $taskPattern='^('+($taskNames -join '|')+')$'
    Write-Host "Checking $(@($taskNames).Count) maintained Xray regressions in $($taskPackages.Count) packages."
    & $taskGo vet -mod=readonly @taskPackages
    if($LASTEXITCODE -ne 0){throw 'Maintained Xray package vetting failed.'}
    # Compile test packages explicitly so build tracing sees them without the
    # test-runner flags used below. Keep binaries outside corresponding source.
    $taskTestOutput=Join-Path $taskCacheRoot 'core-test-binaries'
    New-Item -ItemType Directory -Path $taskTestOutput -Force | Out-Null
    & $taskGo test -c -mod=readonly -o ($taskTestOutput+[IO.Path]::DirectorySeparatorChar) @taskPackages
    if($LASTEXITCODE -ne 0){throw 'Maintained Xray test compilation failed.'}
    & $taskGo test -mod=readonly @taskPackages -run $taskPattern -count=1
    if($LASTEXITCODE -ne 0){throw 'Maintained Xray regression tests failed.'}
}
function Invoke-CorePatches {
    param(
        [string]$Source,
        [System.Collections.IDictionary]$Patches,
        [switch]$PreserveBytes
    )
    # Keep git apply outside the enclosing Wayrill worktree. Otherwise Git can
    # silently skip every path below .tools/. Pin the Windows checkout mode for
    # existing patches and apply byte-exact patches without EOL conversion.
    $previousCeiling = $env:GIT_CEILING_DIRECTORIES
    $autoCrlf = if ($PreserveBytes) { 'false' } else { 'true' }
    try {
        $env:GIT_CEILING_DIRECTORIES = Split-Path $Source -Parent
        foreach ($patch in $Patches.Keys) {
            $file = Join-Path $taskProject $patch
            if ((Get-FileHash -LiteralPath $file).Hash -ne $Patches[$patch]) {
                throw "Xray patch integrity failure: $patch"
            }
            & $taskGit -C $Source -c "core.autocrlf=$autoCrlf" apply --whitespace=error-all $file
            if ($LASTEXITCODE -ne 0) { throw "Cannot apply Xray patch: $patch" }
        }
    } finally {
        $env:GIT_CEILING_DIRECTORIES = $previousCeiling
    }
}
function Reset-CoreSource([string]$Parent, [string]$Commit) {
    $taskParent=[IO.Path]::GetFullPath($Parent)
    $taskDirectory=[IO.Path]::GetFullPath((Join-Path $taskParent "Xray-core-$Commit"))
    if ((Split-Path $taskParent -Parent) -ne [IO.Path]::GetFullPath($taskCacheRoot) -or
        (Split-Path $taskParent -Leaf) -notin @('main-source','tun-source') -or
        (Split-Path $taskDirectory -Parent) -ne $taskParent) { throw 'Invalid generated core source path.' }
    if (Test-Path -LiteralPath $taskParent) {
        if ((Get-Item -LiteralPath $taskParent -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Core source cache must not be a reparse point.' }
    }
    if (Test-Path -LiteralPath $taskDirectory) {
        if ((Resolve-Path -LiteralPath $taskDirectory).Path -ne $taskDirectory -or
            (Get-Item -LiteralPath $taskDirectory -Force).Attributes -band [IO.FileAttributes]::ReparsePoint -or
            @(Get-ChildItem -LiteralPath $taskDirectory -Recurse -Force | Where-Object { $_.Attributes -band [IO.FileAttributes]::ReparsePoint }).Count) { throw 'Core source cache contains an unexpected path or reparse point.' }
        Remove-Item -LiteralPath $taskDirectory -Recurse -Force
    }
    New-Item -ItemType Directory -Path $taskParent -Force | Out-Null
    return $taskDirectory
}
New-Item -ItemType Directory -Path $taskCacheRoot -Force | Out-Null
# Serialize the shared source cache and generated worker-integrity manifest.
$taskBuildLease=[IO.File]::Open((Join-Path $taskCacheRoot 'tun-core-build.lock'),[IO.FileMode]::OpenOrCreate,[IO.FileAccess]::ReadWrite,[IO.FileShare]::None)
$taskOldGoCache=$env:GOCACHE;$taskOldGoMod=$env:GOMODCACHE;$taskOldCGO=$env:CGO_ENABLED;$taskOldGoProcs=$env:GOMAXPROCS
try {
    $taskDependencies=Get-Content (Join-Path $taskProject "service\dependencies.json") -Raw | ConvertFrom-Json
    $taskPin=$taskDependencies.xray
    $taskGoRoot=Join-Path $taskCacheRoot ('go-sdk\go'+$taskPin.build.goVersion)
    $taskGo=Join-Path $taskGoRoot 'go\bin\go.exe'
    $taskDownloads=Join-Path $taskCacheRoot 'downloads\tun'
    $taskGoZip=Join-Path $taskDownloads ('go'+$taskPin.build.goVersion+'.zip')
    $taskCurl=& (Join-Path $PSScriptRoot 'Get-Curl.ps1') -Path $CurlPath
    $taskCommit=$taskPin.sourceCommit
    if ($taskCommit -ne '676eaf66f8f05d4d558ee7a74b4736623d3feeb9') { throw 'Review the TUN extension when updating Xray.' }
    $taskSourceZip=Join-Path $taskDownloads ('xray-source-'+$taskCommit+'.zip')
    New-Item -ItemType Directory -Path $taskDownloads,$TunOutputDirectory -Force | Out-Null
    if(-not (Test-Path $taskGoZip)) {
        & $taskCurl --fail --location --silent --show-error ('https://go.dev/dl/go'+$taskPin.build.goVersion+'.windows-amd64.zip') --output $taskGoZip
        if($LASTEXITCODE -ne 0){throw 'Go download failed.'}
    }
    if((Get-FileHash $taskGoZip).Hash -ne $taskPin.build.goArchiveSha256){throw 'Go archive integrity failure.'}
    if(-not (Test-Path $taskGo)){Expand-Archive $taskGoZip -DestinationPath $taskGoRoot -Force}
    if(-not(Test-Path $taskSourceZip)) {
        & $taskCurl --fail --location --silent --show-error "https://codeload.github.com/XTLS/Xray-core/zip/$taskCommit" --output $taskSourceZip
        if($LASTEXITCODE -ne 0){throw 'Xray source download failed.'}
    }
    if((Get-FileHash $taskSourceZip).Hash -ne $taskPin.sourceArchiveSha256){throw 'Pinned Xray source integrity failure.'}
    $taskSourceParent=Join-Path $taskCacheRoot 'tun-source'
    $taskSource=Reset-CoreSource $taskSourceParent $taskCommit
    # This is a generated cache, not a checkout. Overlaying an archive would retain
    # deleted worker extensions and could compile or ship them in the next build.
    Expand-Archive $taskSourceZip -DestinationPath $taskSourceParent -Force
    # Both upstream UDP repairs are included in this base; apply only app integrations.
    $taskGit=(Get-Command git -ErrorAction Stop).Source
    $taskPatches=[ordered]@{
        $taskPin.build.fakeDnsPatch=$taskPin.build.fakeDnsPatchSha256
        $taskPin.build.utlsHandshakePatch=$taskPin.build.utlsHandshakePatchSha256
        $taskPin.build.resolverActivityPatch=$taskPin.build.resolverActivityPatchSha256
        $taskPin.build.udpSafetyPatch=$taskPin.build.udpSafetyPatchSha256
        $taskPin.build.directIPv6RoutePatch=$taskPin.build.directIPv6RoutePatchSha256
        $taskPin.build.windowsInterfacePatch=$taskPin.build.windowsInterfacePatchSha256
        $taskPin.build.routingFallbackPatch=$taskPin.build.routingFallbackPatchSha256
        $taskPin.build.routingDecisionsPatch=$taskPin.build.routingDecisionsPatchSha256
        $taskPin.build.routeTrafficPatch=$taskPin.build.routeTrafficPatchSha256
    }
    Invoke-CorePatches -Source $taskSource -Patches $taskPatches
    # App-owned executable initialization uses Xray's public listener hook.
    # Copy before both builds; never change the upstream SOCKS package for buffers.
    $taskInitializers=@(Get-ChildItem (Join-Path $taskProject 'service\core-init') -Filter '*.go' -File)
    if($taskInitializers.Count -ne @($taskPin.build.initializerFiles.PSObject.Properties).Count){throw 'Unreviewed Xray initializer file set.'}
    foreach($taskInitializer in $taskInitializers) {
        if((Get-FileHash -LiteralPath $taskInitializer.FullName).Hash -ne $taskPin.build.initializerFiles.($taskInitializer.Name)){throw 'Xray initializer source integrity failure.'}
        Copy-Item -LiteralPath $taskInitializer.FullName -Destination (Join-Path $taskSource ('main\wayrill_init_'+$taskInitializer.Name))
    }
    # Keep each compiled variant intact, including while a build tracer reads it.
    $taskMainSource=Reset-CoreSource (Join-Path $taskCacheRoot 'main-source') $taskCommit
    Copy-Item -LiteralPath $taskSource -Destination $taskMainSource -Recurse
    $taskInitializerTests=@($taskInitializers | Where-Object Name -like '*_test.go' | ForEach-Object {Join-Path $taskMainSource ('main/wayrill_init_'+$_.Name)})
    $taskMainTests=@(foreach($taskPatch in $taskPatches.Keys) {
        foreach($taskMatch in [regex]::Matches([IO.File]::ReadAllText((Join-Path $taskProject $taskPatch)), '(?m)^\+\+\+ b/([^\r\n]+_test\.go)\r?$')) {
            Join-Path $taskMainSource $taskMatch.Groups[1].Value
        }
    })+$taskInitializerTests
    $env:GOCACHE=Join-Path $taskCacheRoot 'go-cache';$env:GOMODCACHE=Join-Path $taskCacheRoot 'go-modules';$env:CGO_ENABLED='0';$env:GOMAXPROCS='8'
    if((& $taskGo version) -notmatch ('^go version go'+[regex]::Escape($taskPin.build.goVersion)+' windows/amd64$')){throw 'Pinned Xray Go toolchain mismatch.'}
    New-Item -ItemType Directory -Path $MainOutputDirectory -Force | Out-Null
    Push-Location $taskMainSource
    try {
        # Preserve the upstream Lua DNS query contract for our context changes.
        if(-not $SkipTests){Invoke-MaintainedCoreTests -Source $taskMainSource -Files $taskMainTests -Controls @{TestDNSScriptQuery='./app/dns';TestDialUDPBindFallback='./transport/internet'}}
        & $taskGo build -mod=readonly -trimpath -buildvcs=false -ldflags ('-s -w -X github.com/xtls/xray-core/core.build='+$taskPin.build.tag) -o (Join-Path $MainOutputDirectory 'xray.exe') ./main
        if($LASTEXITCODE -ne 0){throw 'Patched Xray main core build failed.'}
    }finally{Pop-Location}
    if((Get-FileHash (Join-Path $MainOutputDirectory 'xray.exe')).Hash -ne $taskPin.executableSha256){throw 'Patched Xray executable differs from its audited pin.'}
    # Package the exact main source before private attribution/adapter changes.
    if(-not $BuildOnly) {
        Copy-Item -LiteralPath (Join-Path $taskMainSource 'LICENSE') -Destination $MainOutputDirectory -Force
        Compress-Archive -LiteralPath $taskMainSource -DestinationPath (Join-Path $MainOutputDirectory 'source.zip') -Force
        foreach($taskPatch in $taskPatches.Keys) {
            Copy-Item -LiteralPath (Join-Path $taskProject $taskPatch) -Destination $MainOutputDirectory -Force
        }
    }
    # Only the TUN variant has a device owner and application identities.
    Invoke-CorePatches -Source $taskSource -PreserveBytes -Patches ([ordered]@{
        $taskPin.build.tunAttributionPatch = $taskPin.build.tunAttributionPatchSha256
        $taskPin.build.tunAdapterPatch = $taskPin.build.tunAdapterPatchSha256
    })
    Get-ChildItem (Join-Path $taskProject 'service\tun-core') -Filter '*.go' |
        Copy-Item -Destination (Join-Path $taskSource 'proxy\tun') -Force
    Invoke-CorePatches -Source $taskSource -Patches ([ordered]@{
        $taskPin.build.tunUdpRoutesPatch = $taskPin.build.tunUdpRoutesPatchSha256
        $taskPin.build.tunTcpLifetimePatch = $taskPin.build.tunTcpLifetimePatchSha256
        $taskPin.build.tunPriorityPatch = $taskPin.build.tunPriorityPatchSha256
        $taskPin.build.tunBitTorrentPatch = $taskPin.build.tunBitTorrentPatchSha256
        $taskPin.build.tunRoutingDnsPatch = $taskPin.build.tunRoutingDnsPatchSha256
        $taskPin.build.tunTcpTimingPatch = $taskPin.build.tunTcpTimingPatchSha256
    })
    # UDP initializes the flow table next to the ICMP hook in NewStack.
    # Install the fatal-read callback against that final context.
    Invoke-CorePatches -Source $taskSource -PreserveBytes -Patches @{
        $taskPin.build.tunReadFailurePatch = $taskPin.build.tunReadFailurePatchSha256
    }
    Get-ChildItem (Join-Path $taskProject 'service\core-control') -Filter '*.go' | ForEach-Object { Copy-Item $_.FullName -Destination (Join-Path $taskSource ('main\wayrill_control_'+$_.Name)) -Force }
    Push-Location $taskSource
    try {
        $taskRuntimePackages=@(& $taskGo list -mod=readonly -deps ./main)
        if($LASTEXITCODE -ne 0){throw 'Cannot verify TUN runtime dependencies.'}
        if(@($taskRuntimePackages | Where-Object { $_ -match '^gvisor\.dev/gvisor(?:/|$)' }).Count){throw 'Obsolete gVisor code is linked into the TUN runtime.'}
        if(-not $SkipTests){
            $taskTunTests=@(Get-ChildItem (Join-Path $taskProject 'service/tun-core') -Filter '*_test.go' | ForEach-Object {Join-Path $taskSource ('proxy/tun/'+$_.Name)})
            foreach ($package in 'proxy/freedom','app/dns','app/router','app/dispatcher') {
                $taskTunTests+=@(Get-ChildItem (Join-Path $taskSource $package) -Filter 'wayrill_*_test.go' | ForEach-Object FullName)
            }
            $taskTunTests+=@(Get-ChildItem (Join-Path $taskProject 'service/core-control') -Filter '*_test.go' | ForEach-Object {Join-Path $taskSource ('main/wayrill_control_'+$_.Name)})
            $taskTunInitializers=@($taskInitializers | Where-Object Name -like '*_test.go' | ForEach-Object {Join-Path $taskSource ('main/wayrill_init_'+$_.Name)})
            Invoke-MaintainedCoreTests -Source $taskSource -Files ($taskTunTests+$taskTunInitializers)
        }
        & $taskGo build -mod=readonly -trimpath -buildvcs=false -ldflags '-s -w' -o (Join-Path $TunOutputDirectory 'wayrill-tun.exe') ./main
        if($LASTEXITCODE -ne 0){throw 'TUN worker build failed.'}
    }finally{Pop-Location}
    $taskHash=(Get-FileHash (Join-Path $TunOutputDirectory 'wayrill-tun.exe')).Hash.ToLowerInvariant()
    if($BuildOnly) {
        $taskManifest=Get-Content (Join-Path $taskProject 'service/daemon/src/tun-core-manifest.json') -Raw | ConvertFrom-Json
        if($taskManifest.sha256 -ne $taskHash -or $taskManifest.sourceCommit -ne $taskCommit -or $taskManifest.goVersion -ne $taskPin.build.goVersion) { throw 'TUN worker differs from its audited pin.' }
        Write-Host "Both pinned Xray cores built; packaging and manifest updates were not requested."
        return
    }
    $taskPinFile=Join-Path $taskProject 'service\daemon\src\tun-core-manifest.json'
    $taskPinText=[ordered]@{sha256=$taskHash;sourceCommit=$taskCommit;goVersion=$taskPin.build.goVersion} | ConvertTo-Json
    if (!(Test-Path -LiteralPath $taskPinFile) -or [IO.File]::ReadAllText($taskPinFile).TrimEnd() -cne $taskPinText) {
        Set-Content -LiteralPath $taskPinFile -Value $taskPinText -Encoding utf8NoBOM
    }
    Copy-Item (Join-Path $taskSource 'LICENSE'),(Join-Path $taskProject 'service\tun-core\wayrill_windows.go') -Destination $TunOutputDirectory -Force
    $taskWintun=$taskDependencies.wintun
    $taskWintunZip=Join-Path $taskDownloads ('wintun-'+$taskWintun.version+'.zip')
    $taskWintunCache=Join-Path $taskCacheRoot 'service-deps/wintun'
    if (-not (Test-Path -LiteralPath (Join-Path $taskWintunCache $taskWintun.archiveSha256.ToLowerInvariant())) -and
        -not (Test-Path -LiteralPath $taskWintunZip)) {
        & $taskCurl --fail --location --silent --show-error $taskWintun.url --output $taskWintunZip
        if ($LASTEXITCODE -ne 0) { throw 'Wintun download failed.' }
    }
    $taskWintunPackage=& (Join-Path $PSScriptRoot 'Get-PinnedDependency.ps1') -Archive $taskWintunZip -ArchiveHash $taskWintun.archiveSha256 -CacheRoot $taskWintunCache
    $taskWintunDll=Join-Path $taskWintunPackage.Root 'wintun/bin/amd64/wintun.dll'
    if ((Get-FileHash -LiteralPath $taskWintunDll).Hash -ne $taskWintun.dllSha256) { throw 'Wintun DLL SHA-256 mismatch.' }
    foreach ($taskDirectory in $MainOutputDirectory,$TunOutputDirectory) {
        Copy-Item -LiteralPath $taskWintunDll -Destination $taskDirectory -Force
        Copy-Item -LiteralPath (Join-Path $taskWintunPackage.Root 'wintun/LICENSE.txt') -Destination (Join-Path $taskDirectory 'LICENSE-Wintun') -Force
    }
    # Corresponding patched source is shipped for MPL changes and reproducibility.
    Compress-Archive -LiteralPath $taskSource -DestinationPath (Join-Path $TunOutputDirectory 'source.zip') -Force
    Write-Host "Pinned TUN attribution worker: $taskHash"
} finally {
    $env:GOCACHE=$taskOldGoCache;$env:GOMODCACHE=$taskOldGoMod;$env:CGO_ENABLED=$taskOldCGO;$env:GOMAXPROCS=$taskOldGoProcs
    $taskBuildLease.Dispose()
}
