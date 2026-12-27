param(
    [Parameter(Mandatory)][string]$CorePath,
    [Parameter(Mandatory)][ValidateSet('core-tests','aquifer-core-tests')][string]$Suite
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$source = Split-Path $CorePath -Parent
$manifest = Join-Path (Split-Path $source -Parent) 'manifest.json'
$packaged = (Split-Path $source -Leaf) -eq 'xray' -and (Test-Path -LiteralPath $manifest -PathType Leaf)
if ($packaged) {
    $package = Get-Content -LiteralPath $manifest -Raw | ConvertFrom-Json
} else {
    # A standalone -CorePath has no service package to supply its DAT pair.
    & (Join-Path $PSScriptRoot 'Get-ResourceAssets.ps1')
    $source = Join-Path $root 'service/resource-assets'
}

$fixture = Join-Path $root ".tools/$Suite/$([Guid]::NewGuid().ToString('N'))"
New-Item -ItemType Directory -Path $fixture -Force | Out-Null
foreach ($name in 'geoip.dat', 'geosite.dat') {
    $target = Join-Path $fixture $name
    Copy-Item -LiteralPath (Join-Path $source $name) -Destination $target
    if ($packaged) {
        $entry = @($package.files | Where-Object { $_.path.Replace('\','/') -eq "xray/$name" })
        if ($entry.Count -ne 1 -or (Get-FileHash -LiteralPath $target).Hash -ne $entry[0].sha256) {
            throw "Test resource $name does not match the service package."
        }
    }
}
$fixture
