param(
    [ValidateSet('service', 'desktop', 'capture', 'aquifer', 'pool')]
    [string[]]$Component = @('service', 'desktop', 'capture', 'aquifer', 'pool'),
    [switch]$SkipTests,
    [string]$CurlPath
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'Enter-BuildEnvironment.ps1')
Push-Location $taskProject
try {
    foreach ($taskComponent in $Component | Select-Object -Unique) {
        $taskRelativeManifest = switch ($taskComponent) {
            service { 'service/Cargo.toml' }
            desktop { 'src-tauri/Cargo.toml' }
            capture { 'service/capture/Cargo.toml' }
            aquifer { 'aquifer/src-tauri/Cargo.toml' }
            pool { 'src-tauri/pool/Cargo.toml' }
        }
        $taskManifest = Join-Path $taskProject $taskRelativeManifest
        $taskPreviousTauri = $env:TAURI_CONFIG
        $taskPreviousFlags = $env:RUSTFLAGS
        try {
            if ($taskComponent -eq 'desktop') {
                # Unit tests do not package the installer or its service payload.
                $env:TAURI_CONFIG = [IO.File]::ReadAllText((Join-Path $taskProject 'src-tauri/tauri.dev.conf.json'))
            } else {
                # Match the service and capture release builds' static CRT.
                $env:RUSTFLAGS = ($env:RUSTFLAGS + ' -C target-feature=+crt-static').Trim()
            }
            if ($taskComponent -eq 'service') {
                & (Join-Path $PSScriptRoot 'Build-Timezone.ps1') -PrepareOnly -CheckX86 -SkipTests:$SkipTests -CurlPath $CurlPath
                & (Join-Path $PSScriptRoot 'Get-ResourceAssets.ps1') -IncludeRegional:(-not $SkipTests) -CurlPath $CurlPath
                if (-not $SkipTests) {
                    # Synthetic build/installer contracts; no installation or system changes.
                    foreach ($taskScript in @('Test-PackageCleanup.ps1', 'Test-ResourceAssets.ps1', 'Test-InstallerResources.ps1', 'Test-InstallerRetirement.ps1', 'Test-CompanionSetup.ps1', 'Test-CompanionRetirement.ps1')) {
                        & (Join-Path $PSScriptRoot $taskScript)
                    }
                }
            }
            Write-Host "Checking native $taskComponent"
            if ($taskComponent -ne 'capture') {
                # Check the resolved graph, including renamed and transitive dependencies.
                $taskTree = & cargo tree --manifest-path $taskManifest --locked --workspace --prefix none --edges normal,build
                if ($LASTEXITCODE) { throw "Cannot inspect native dependencies for $taskComponent." }
                if ($taskTree -match '^wayrill-capture ') {
                    throw "The GPL attribution worker must stay a separate process from $taskComponent."
                }
            }
            & cargo fmt --manifest-path $taskManifest --all -- --check
            if ($LASTEXITCODE) { throw "$taskComponent formatting failed." }
            $taskCheckArgs = @('--manifest-path', $taskManifest, '--locked')
            if ($taskComponent -eq 'service') { $taskCheckArgs += '--workspace' }
            & (Join-Path $PSScriptRoot 'Check-Clippy.ps1') @taskCheckArgs
            if (-not $SkipTests) {
                & cargo test @taskCheckArgs
                if ($LASTEXITCODE) { throw "$taskComponent tests failed." }
            }
        } finally {
            $env:TAURI_CONFIG = $taskPreviousTauri
            $env:RUSTFLAGS = $taskPreviousFlags
        }
    }
} finally { Pop-Location }
