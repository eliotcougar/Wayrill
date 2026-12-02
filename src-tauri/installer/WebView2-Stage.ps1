param(
    [Parameter(Mandatory = $true)]
    [ValidateSet('Protect', 'Download', 'Verify')]
    [string]$Action,
    [Parameter(Mandatory = $true)]
    [string]$Root,
    [Parameter(Mandatory = $true)]
    [string]$Directory,
    [string]$Payload
)

$ErrorActionPreference = 'Stop'
$systemSid = [Security.Principal.SecurityIdentifier]::new('S-1-5-18')
$administratorsSid = [Security.Principal.SecurityIdentifier]::new('S-1-5-32-544')
$allowedSids = @($systemSid.Value, $administratorsSid.Value)

function Get-NormalizedPath([string]$Path) {
    return [IO.Path]::GetFullPath($Path).TrimEnd('\')
}

function Assert-RegularDirectory([string]$Path) {
    $item = Get-Item -LiteralPath $Path -Force
    if (-not $item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'WebView2 staging contains a redirected directory.'
    }
}

function Assert-PrivateAcl([string]$Path) {
    $acl = Get-Acl -LiteralPath $Path
    $owner = $acl.GetOwner([Security.Principal.SecurityIdentifier]).Value
    if (-not $acl.AreAccessRulesProtected -or $owner -ne $administratorsSid.Value) {
        throw 'WebView2 staging permissions are not protected.'
    }
    $rules = @($acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]))
    if ($rules.Count -ne $allowedSids.Count) {
        throw 'WebView2 staging has an unexpected access-rule count.'
    }
    $observedSids = @{}
    foreach ($rule in $rules) {
        if ($rule.AccessControlType -ne [Security.AccessControl.AccessControlType]::Allow -or
            $rule.IdentityReference.Value -notin $allowedSids -or
            ($rule.FileSystemRights -band [Security.AccessControl.FileSystemRights]::FullControl) -ne
                [Security.AccessControl.FileSystemRights]::FullControl) {
            throw 'WebView2 staging grants access to an unexpected principal.'
        }
        $observedSids[$rule.IdentityReference.Value] = $true
    }
    foreach ($principal in $allowedSids) {
        if (-not $observedSids.ContainsKey($principal)) {
            throw 'WebView2 staging is missing a required administrator access rule.'
        }
    }
}

function Protect-PrivateItem([IO.FileSystemInfo]$Item) {
    if ($Item.PSIsContainer) {
        $acl = [Security.AccessControl.DirectorySecurity]::new()
        $inheritance = (
            [Security.AccessControl.InheritanceFlags]::ContainerInherit -bor
            [Security.AccessControl.InheritanceFlags]::ObjectInherit
        )
        $acl.SetAccessRuleProtection($true, $false)
        $acl.SetOwner($administratorsSid)
        foreach ($principal in @($systemSid, $administratorsSid)) {
            $rule = [Security.AccessControl.FileSystemAccessRule]::new(
                $principal,
                [Security.AccessControl.FileSystemRights]::FullControl,
                $inheritance,
                [Security.AccessControl.PropagationFlags]::None,
                [Security.AccessControl.AccessControlType]::Allow
            )
            $acl.AddAccessRule($rule)
        }
    } else {
        $acl = [Security.AccessControl.FileSecurity]::new()
        $acl.SetAccessRuleProtection($true, $false)
        $acl.SetOwner($administratorsSid)
        foreach ($principal in @($systemSid, $administratorsSid)) {
            $rule = [Security.AccessControl.FileSystemAccessRule]::new(
                $principal,
                [Security.AccessControl.FileSystemRights]::FullControl,
                [Security.AccessControl.AccessControlType]::Allow
            )
            $acl.AddAccessRule($rule)
        }
    }
    Set-Acl -LiteralPath $Item.FullName -AclObject $acl
    Assert-PrivateAcl $Item.FullName
}

$rootPath = Get-NormalizedPath $Root
$expectedRoot = Get-NormalizedPath ([Environment]::GetFolderPath([Environment+SpecialFolder]::ProgramFiles))
$directoryPath = Get-NormalizedPath $Directory
if ($rootPath -ine $expectedRoot -or
    [IO.Path]::GetDirectoryName($directoryPath) -ine $rootPath) {
    throw 'WebView2 staging is outside protected Program Files.'
}
Assert-RegularDirectory $rootPath
Assert-RegularDirectory $directoryPath

if ($Action -eq 'Protect') {
    Protect-PrivateItem (Get-Item -LiteralPath $directoryPath -Force)
    foreach ($item in @(Get-ChildItem -LiteralPath $directoryPath -Force)) {
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw 'WebView2 staging contains a reparse point.'
        }
        Protect-PrivateItem $item
    }
    exit 0
}

if (-not $Payload) {
    throw 'WebView2 payload path is missing.'
}
$payloadPath = Get-NormalizedPath $Payload
if ([IO.Path]::GetDirectoryName($payloadPath) -ine $directoryPath) {
    throw 'WebView2 payload is outside its staging directory.'
}
Assert-PrivateAcl $directoryPath
if ($Action -eq 'Download') {
    if (Test-Path -LiteralPath $payloadPath) {
        throw 'WebView2 download destination already exists.'
    }
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    Invoke-WebRequest -UseBasicParsing -MaximumRedirection 5 -TimeoutSec 120 `
        -Uri 'https://go.microsoft.com/fwlink/p/?LinkId=2124703' -OutFile $payloadPath
    exit 0
}
$payloadItem = Get-Item -LiteralPath $payloadPath -Force
if ($payloadItem.PSIsContainer -or ($payloadItem.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
    throw 'WebView2 payload is not a regular file.'
}
Protect-PrivateItem $payloadItem

$signature = Get-AuthenticodeSignature -LiteralPath $payloadPath
$signerName = if ($signature.SignerCertificate) {
    $signature.SignerCertificate.GetNameInfo(
        [Security.Cryptography.X509Certificates.X509NameType]::SimpleName,
        $false
    )
} else {
    ''
}
if ($signature.Status -ne [Management.Automation.SignatureStatus]::Valid -or
    $signerName -cne 'Microsoft Corporation') {
    throw 'WebView2 payload does not have a valid Microsoft Authenticode signature.'
}
