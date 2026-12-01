$ErrorActionPreference='Stop'
$project=Split-Path $PSScriptRoot -Parent
. (Join-Path $project 'service/scripts/Companion-Setup.ps1')
$fixture=Join-Path ([IO.Path]::GetTempPath()) ('wayrill-companion-'+[Guid]::NewGuid().ToString('N'))
$script:checks=0
function Assert-Companion($Condition,[string]$Message){$script:checks++;if(-not $Condition){throw $Message}}
function Expect-CompanionFailure([scriptblock]$Action){$failed=$false;try{& $Action|Out-Null}catch{$failed=$true};Assert-Companion $failed 'Expected a guarded setup failure.'}
function Find-CompanionBrowser([string]$Id){return $null}
$script:machineRegistry=@()
function Get-CompanionMachineSlots {return $script:machineRegistry}
$script:registry=@{};$script:shared=$false;$script:writes=0;$script:failAt=0
function SlotId($Slot){if($script:shared){return $Slot.key};return $Slot.key+'/'+$Slot.view}
function Get-CompanionSlots {
 foreach($family in $script:CompanionFamilies.Keys){foreach($view in @('Registry32','Registry64')){
  $slot=[pscustomobject]@{family=$family;view=$view;key=$script:CompanionFamilies[$family]+'\NativeMessagingHosts\'+$script:CompanionName;value=$null;extra=$false}
  $slot.value=$script:registry[(SlotId $slot)];$slot
 }}
}
function Set-CompanionSlot($Slot,$Expected,$Value){
 $id=SlotId $Slot
 if($script:registry[$id] -cne $Expected){return $false}
 $script:writes++
 if($script:failAt -and $script:writes -eq $script:failAt){throw 'Synthetic registry write failure.'}
 $script:registry[$id]=$Value
 return $true
}
try{
 New-Item -ItemType Directory -Path $fixture|Out-Null
 $script:CompanionRoot=Join-Path $fixture 'user/Wayrill/Companion'
 $legacyParent=Split-Path $script:CompanionRoot -Parent
 Protect-CompanionDirectory $legacyParent
 $legacyRoot=New-Item -ItemType Directory -Path $script:CompanionRoot
 $acl=Get-Acl -LiteralPath $legacyRoot.FullName
 $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new([Security.Principal.SecurityIdentifier]::new('S-1-5-32-545'),'ReadAndExecute','Allow'))
 Set-CompanionDirectoryAcl $legacyRoot $acl
 Expect-CompanionFailure {Assert-CompanionProtectedPath $script:CompanionRoot -SealLegacyRoot}
 $acl=Get-Acl -LiteralPath $legacyRoot.FullName
 Assert-Companion (-not $acl.AreAccessRulesProtected) 'Migration preserves an unsafe legacy directory for explicit repair.'
 $acl.PurgeAccessRules([Security.Principal.SecurityIdentifier]::new('S-1-5-32-545'))
 Set-CompanionDirectoryAcl $legacyRoot $acl
 Expect-CompanionFailure {Assert-CompanionProtectedPath $script:CompanionRoot}
 Assert-CompanionProtectedPath $script:CompanionRoot -SealLegacyRoot
 Assert-CompanionProtectedPath $script:CompanionRoot
 Assert-Companion ((Get-Acl -LiteralPath $legacyRoot.FullName).AreAccessRulesProtected) 'Legacy Program Files registration seals a trusted per-user directory without replacing its contents.'
 $script:CompanionPackage=Join-Path $fixture ('package space-'+[char]0x754c)
 $script:CompanionExtension=Join-Path $script:CompanionPackage 'extension'
 $script:CompanionHostSource=Join-Path $fixture 'portable/Service/wayrill-companion.exe'
 $script:CompanionHost=Join-Path $script:CompanionRoot 'wayrill-companion.exe'
 New-Item -ItemType Directory -Path $script:CompanionExtension -Force|Out-Null
 New-Item -ItemType Directory -Path (Split-Path $script:CompanionHostSource -Parent) -Force|Out-Null
 [IO.File]::WriteAllBytes($script:CompanionHostSource,[byte[]]@(1))
 $timezoneSource=Join-Path (Split-Path $script:CompanionHostSource -Parent) 'timezone'
 New-Item -ItemType Directory -Path $timezoneSource -Force|Out-Null
 [IO.File]::WriteAllBytes((Join-Path $timezoneSource 'wayrill-timezone.exe'),[byte[]]@(2))
 [IO.File]::WriteAllBytes((Join-Path $fixture 'portable/wayrill.exe'),[byte[]]@(3))
 Copy-Item -LiteralPath (Join-Path $project 'extensions/companion/manifest.json') -Destination $script:CompanionExtension
 $manifest=Get-Content -Raw -Encoding UTF8 (Join-Path $script:CompanionExtension 'manifest.json')|ConvertFrom-Json
 $hash=[Security.Cryptography.SHA256]::Create();try{$hex=([BitConverter]::ToString($hash.ComputeHash([Convert]::FromBase64String($manifest.key)))).Replace('-','').Substring(0,32)}finally{$hash.Dispose()}
 $computed=-join @($hex.ToCharArray()|ForEach-Object {[char](97+[Convert]::ToInt32([string]$_,16))})
 Assert-Companion ($computed -ceq $script:CompanionId) 'Bundled manifest must retain the registered stable ID.'
 $firefox=Get-Content -Raw -Encoding UTF8 (Join-Path $project 'extensions/companion/firefox.json')|ConvertFrom-Json
 Assert-Companion ($firefox.gecko.id -ceq $script:CompanionFirefoxId) 'The Firefox native allowlist must match the signing identity.'
 foreach($share in @($false,$true)){
  $script:shared=$share;$script:registry=@{};$script:writes=0
  $state=Set-CompanionRegistration
  Assert-Companion $state.registered 'All shared browser families must be registered.'
  $native=Get-Content -Raw -Encoding UTF8 (Join-Path $script:CompanionRoot 'com.wayrill.companion.chrome.json')|ConvertFrom-Json
  $runtime=Split-Path $native.path -Parent
  Assert-Companion ($native.path -ceq $script:CompanionHost -and (Split-Path $runtime -Parent) -ieq $script:CompanionRoot) 'Browser registrations must launch only the protected per-user host copy.'
  $binaries=Get-Content -Raw -Encoding UTF8 (Join-Path $runtime 'binaries.json')|ConvertFrom-Json
  Assert-Companion ($binaries.version -eq 1 -and $binaries.files.'wayrill-companion.exe' -match '^[a-f0-9]{64}$' -and $binaries.files.'timezone/wayrill-timezone.exe' -match '^[a-f0-9]{64}$' -and $binaries.files.'wayrill.exe' -match '^[a-f0-9]{64}$') 'The staged host, timezone identity helper and desktop must have pinned hashes.'
  Assert-Companion (([IO.File]::ReadAllBytes($script:CompanionHost))[0] -eq 1 -and ([IO.File]::ReadAllBytes((Join-Path $runtime 'timezone/wayrill-timezone.exe')))[0] -eq 2 -and ([IO.File]::ReadAllBytes((Join-Path $runtime 'wayrill.exe')))[0] -eq 3) 'Registration must copy every executable away from the mutable package.'
  Assert-Companion ((Get-Acl -LiteralPath $script:CompanionRoot).AreAccessRulesProtected) 'The staged runtime must not inherit a package or parent directory DACL.'
  if(-not $share){
   [IO.File]::WriteAllBytes($script:CompanionHostSource,[byte[]]@(9))
   $changed=Get-CompanionState
   Assert-Companion (-not $changed.registered -and ([IO.File]::ReadAllBytes($script:CompanionHost))[0] -eq 1) 'Replacing the package host must not change the launch target and must require explicit repair.'
   $new=Set-CompanionRegistration
   Assert-Companion ($new.registered -and $script:CompanionHost -cne $native.path -and ([IO.File]::ReadAllBytes($native.path))[0] -eq 1) 'Repair must publish a complete new generation while leaving the old runtime available for recovery.'
   [IO.File]::WriteAllBytes($script:CompanionHostSource,[byte[]]@(1))
   $state=Set-CompanionRegistration
   Assert-Companion ($state.registered -and $script:CompanionHost -ceq $native.path) 'Repair must reuse an intact generation when returning to the same package.'
  }
  $firefoxNative=Get-Content -Raw -Encoding UTF8 (Join-Path $script:CompanionRoot 'com.wayrill.companion.firefox.json')|ConvertFrom-Json
  Assert-Companion ($firefoxNative.allowed_extensions.Count -eq 1 -and $firefoxNative.allowed_extensions[0] -ceq $script:CompanionFirefoxId -and -not $firefoxNative.allowed_origins) 'Firefox authorizes only its signed add-on ID, never Chromium origins.'
  Assert-Companion ($state.origins.Count -eq 1 -and $state.origins[0] -ceq $script:CompanionId) 'Only stable origin is enabled by default.'
  $state=Set-CompanionRegistration -Id ('b'*32)
  Assert-Companion ($state.origins.Count -eq 2) 'An explicitly supplied legacy ID is allowed.'
  $state=Set-CompanionRegistration -Id ('c'*32)
  Assert-Companion ($state.origins.Count -eq 3 -and $state.origins -contains ('b'*32)) 'Connecting an Opera copy preserves the already authorized Chrome copy.'
  $firefoxNative=Get-Content -Raw -Encoding UTF8 (Join-Path $script:CompanionRoot 'com.wayrill.companion.firefox.json')|ConvertFrom-Json
  Assert-Companion ($firefoxNative.allowed_extensions.Count -eq 1 -and $firefoxNative.allowed_extensions[0] -ceq $script:CompanionFirefoxId) 'Adding Chromium copies does not broaden Firefox authorization.'
  $state=Set-CompanionRegistration
  Assert-Companion ($state.origins.Count -eq 1) 'Use bundled copy revokes older IDs.'
  $state=Set-CompanionRegistration -Remove
  Assert-Companion (-not $state.registered -and @($script:registry.Values|Where-Object {$_}).Count -eq 0) 'Global disconnect removes every physical view without leaving Edge fallback.'
  $state=Set-CompanionRegistration -Remove
  Assert-Companion (-not $state.registered) 'Repeated disconnect is harmless.'
 }
 $script:shared=$false;$script:registry=@{}
 $old=Join-Path $script:CompanionRoot 'com.wayrill.companion.chrome.json'
 [IO.File]::WriteAllText($old,'malformed old manifest')
 $slot=@(Get-CompanionSlots)[0];$script:registry[(SlotId $slot)]=$old
 $state=Set-CompanionRegistration -Remove
 Assert-Companion (-not(Test-Path $old)) 'Malformed app-owned legacy manifest can be disconnected without ID or old executable.'
 $script:registry[(SlotId $slot)]=$old
 $state=Set-CompanionRegistration
 Assert-Companion $state.registered 'A missing legacy manifest can be repaired.'
 $state=Set-CompanionRegistration -Remove
 $script:writes=0;$script:failAt=3
 Expect-CompanionFailure {Set-CompanionRegistration -Id ('c'*32)}
 $script:failAt=0
 Assert-Companion (-not(Test-Path $old)) 'Failed registration removes the newly published manifests.'
 Assert-Companion (@($script:registry.Values|Where-Object {$_}).Count -eq 0) 'Failed registration rolls back the registry writes it made.'
 Assert-Companion (-not(Test-Path (Get-CompanionSetupJournalPath))) 'Completed rollback retires the journal.'

 $register=New-CompanionSetupPlan -Id ('c'*32)
 Write-CompanionSetupJournal $register
 $firstFile=$register.files|Where-Object name -eq 'com.wayrill.companion.chrome.json'
 Write-CompanionFile $old ([Convert]::FromBase64String($firstFile.after))
 $script:registry[(SlotId $slot)]=$old
 $state=Get-CompanionStatus
 Assert-Companion ($state.registered -and $state.origins -contains ('c'*32)) 'Status resumes an interrupted registration with the original authorized IDs.'
 Assert-Companion (-not(Test-Path (Get-CompanionSetupJournalPath))) 'Resuming registration clears the journal.'

 $remove=New-CompanionSetupPlan -Remove
 Write-CompanionSetupJournal $remove
 $script:registry[(SlotId $slot)]=$null
 $chromeSlot=@(Get-CompanionSlots|Where-Object {$_.family -eq 'chrome' -and $_.view -eq 'Registry64'})[0]
 $edited=[IO.File]::ReadAllText($old)+[Environment]::NewLine
 [IO.File]::WriteAllText($old,$edited,[Text.UTF8Encoding]::new($false))
 $state=Get-CompanionStatus
 Assert-Companion ($state.partial -and -not $state.registered -and $state.issues.Count -gt 0) 'Status shows a partial removal with an external conflict.'
 Assert-Companion ($script:registry[(SlotId $chromeSlot)] -ceq $old -and [IO.File]::ReadAllText($old) -ceq $edited) 'Recovery preserves an externally edited manifest and its browser reference.'
 Assert-Companion (@($script:registry.Values|Where-Object {$_}).Count -eq 1) 'Removal recovery completes the unaffected slots.'
 $state=Set-CompanionRegistration
 $edge=Join-Path $script:CompanionRoot 'com.wayrill.companion.edge.json'
 $script:machineRegistry=@([pscustomobject]@{family='edge';value=$edge})
 $remove=New-CompanionSetupPlan -Remove
 Write-CompanionSetupJournal $remove
 $firefoxPath=Join-Path $script:CompanionRoot 'com.wayrill.companion.firefox.json'
 [IO.File]::WriteAllBytes($firefoxPath,[byte[]]::new(65537))
 $state=Get-CompanionStatus
 Assert-Companion ((Test-Path $edge) -and $state.issues.Count -gt 0) 'Removal preserves a manifest referenced by a machine-wide registration.'
 Assert-Companion ((Get-Item -LiteralPath $firefoxPath).Length -eq 65537 -and -not(Test-Path (Get-CompanionSetupJournalPath))) 'An externally replaced file is preserved without blocking recovery of other browsers.'
 $script:machineRegistry=@()
 Remove-Item -LiteralPath $firefoxPath
 $state=Set-CompanionRegistration
 $foreign=Join-Path $fixture 'foreign.json';[IO.File]::WriteAllText($foreign,'{"name":"unrelated.product","type":"stdio"}')
 $script:registry[(SlotId $slot)]=$foreign
 $writes=$script:writes
 Expect-CompanionFailure {Set-CompanionRegistration}
 Expect-CompanionFailure {Set-CompanionRegistration -Remove}
 Assert-Companion ($script:writes -eq $writes -and (Test-Path $foreign)) 'Foreign registrations and files remain unchanged.'
 $external=Join-Path $fixture 'old-package-manifest.json'
 [IO.File]::WriteAllText($external,(@{name=$script:CompanionName;description='Wayrill Companion read-only route observations';type='stdio';path='C:\missing-package\wayrill-companion.exe';allowed_origins=@('chrome-extension://'+('d'*32)+'/')}|ConvertTo-Json))
 $script:registry[(SlotId $slot)]=$external
 Remove-Item -LiteralPath $script:CompanionHostSource
 Remove-Item -LiteralPath $script:CompanionHost
 $state=Set-CompanionRegistration -Remove
 Assert-Companion (-not $state.available -and -not $state.registered) 'Removal works when current and former binaries are missing.'
 Assert-Companion (Test-Path $external) 'Disconnect never deletes an external package manifest or its parent.'
 $script:registry[(SlotId $slot)]=Join-Path $fixture 'deleted-old-package/com.wayrill.companion.json'
 $state=Set-CompanionRegistration -Remove
 Assert-Companion (-not $state.registered -and -not $script:registry[(SlotId $slot)]) 'A dangling product-named registration outside the current directory needs no old files.'
 Expect-CompanionFailure {Set-CompanionRegistration -Id ('x'*32)}
 Write-Output ('Companion setup contracts passed: '+$script:checks)
}finally{
 # Only this uniquely created fixture may be removed.
 if((Split-Path $fixture -Parent) -ne [IO.Path]::GetTempPath().TrimEnd('\') -or (Split-Path $fixture -Leaf) -notlike 'wayrill-companion-*'){throw 'Unexpected fixture cleanup path.'}
 if(Test-Path -LiteralPath $fixture){Remove-Item -LiteralPath $fixture -Recurse -Force}
}
