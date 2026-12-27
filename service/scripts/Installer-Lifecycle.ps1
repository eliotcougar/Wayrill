# Shared by installation and removal. Owner-scoped desktop and helper retirement.
function Invoke-WayrillWithoutCompanion([string]$Path,[string]$OwnerSid,[scriptblock]$Action) {
    if (-not (Test-Path -LiteralPath $Path)) { & $Action; return }
    $taskFile=Get-Item -LiteralPath $Path -Force
    if ($taskFile.PSIsContainer -or $taskFile.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'The Companion bridge is not a regular file.' }
    $taskRetired=$Path+'.'+[Guid]::NewGuid().ToString('N')+'.retired'
    $taskSession=[Diagnostics.Process]::GetCurrentProcess().SessionId
    # Renaming a mapped image is allowed. Removing the registered launch path
    # first prevents open popups from respawning it while setup replaces files.
    Move-Item -LiteralPath $Path -Destination $taskRetired
    try {
        $taskDeadline=[DateTime]::UtcNow.AddSeconds(15)
        do {
            foreach($taskInstance in @(Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -in @($Path,$taskRetired) })) {
                $taskProcess=Get-Process -Id $taskInstance.ProcessId -ErrorAction SilentlyContinue
                if (-not $taskProcess) { continue }
                try {
                    # Keep the process object alive before checking its identity;
                    # a recycled PID must never select an unrelated application.
                    $null=$taskProcess.Handle
                    if ($taskProcess.HasExited) { continue }
                    $taskCurrent=Get-CimInstance Win32_Process -Filter "ProcessId=$($taskProcess.Id)"
                    if (-not $taskCurrent -or $taskCurrent.ExecutablePath -notin @($Path,$taskRetired)) { continue }
                    $taskOwner=(Invoke-CimMethod -InputObject $taskCurrent -MethodName GetOwnerSid).Sid
                    if ($taskOwner -ne $OwnerSid -or $taskCurrent.SessionId -ne $taskSession) { throw 'Wayrill Companion is open in another desktop session. Close it there before retrying setup.' }
                    # Native hosts have no unsaved state. Closing their pipe makes
                    # the extension reconnect; browsers and the GUI are untouched.
                    $taskProcess.Kill()
                    if (-not $taskProcess.WaitForExit(5000)) { throw 'The Companion bridge did not close.' }
                } catch {
                    if (-not $taskProcess.HasExited) { throw }
                } finally { $taskProcess.Dispose() }
            }
            try {
                # Also excludes a late CreateProcess already opening the old image.
                $taskExclusive=[IO.File]::Open($taskRetired,'Open','ReadWrite','None')
                $taskExclusive.Dispose()
                break
            } catch [IO.IOException] {
                if ([DateTime]::UtcNow -ge $taskDeadline) { throw 'The Companion bridge is still in use. Close its popup and retry setup.' }
                Start-Sleep -Milliseconds 100
            }
        } while ($true)
        & $Action
        if (Test-Path -LiteralPath $taskRetired) { Remove-Item -LiteralPath $taskRetired -Force }
    } catch {
        # Preparation failure must leave the existing browser integration usable.
        if ((Test-Path -LiteralPath $taskRetired) -and -not (Test-Path -LiteralPath $Path)) { Move-Item -LiteralPath $taskRetired -Destination $Path }
        throw
    }
}
function Protect-WayrillInstallerFile([string]$Path) {
    $taskAcl=[Security.AccessControl.FileSecurity]::new()
    $taskAcl.SetAccessRuleProtection($true,$false)
    $taskAcl.SetOwner([Security.Principal.SecurityIdentifier]::new('S-1-5-18'))
    foreach($taskSid in @('S-1-5-18','S-1-5-32-544')) {
        $taskAcl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new([Security.Principal.SecurityIdentifier]::new($taskSid),[Security.AccessControl.FileSystemRights]::FullControl,[Security.AccessControl.AccessControlType]::Allow))
    }
    Set-Acl -LiteralPath $Path -AclObject $taskAcl
}
function Get-WayrillStartupError {
    $taskErrorFile=Join-Path $env:ProgramData 'Wayrill\last-service-error.json'
    if (Test-Path -LiteralPath $taskErrorFile) {
        try {
            $taskFailure=Get-Content -LiteralPath $taskErrorFile -Raw -Encoding UTF8 | ConvertFrom-Json
            return "Service startup failed ($($taskFailure.code)): $($taskFailure.message)"
        } catch { }
    }
    return 'The networking service failed to start. Check Windows Event Viewer and ProgramData\Wayrill\last-service-error.json from an Administrator PowerShell window.'
}
function Start-WayrillInstalledService {
    try {
        Start-Service -Name WayrillService
        # Service startup can re-enumerate both retained TUN adapters.
        (Get-Service WayrillService).WaitForStatus('Running',[TimeSpan]::FromSeconds(300))
    } catch { throw (Get-WayrillStartupError) }
}
function Invoke-WayrillInstallerApi {
    param([ValidateSet('service.status','service.activity','system.capture.get','core.stop','core.stopForUpgrade','core.prepareUpgrade')][string]$Method,[string]$OwnerSid)
    $taskCli=Join-Path $env:ProgramFiles 'Wayrill\Service\wayrillctl.exe'
    $taskSid=[Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    if ($taskSid -eq $OwnerSid -or $taskSid -eq 'S-1-5-18') {
        $taskText=(& $taskCli call $Method | Out-String)
        $taskExit=$LASTEXITCODE
    } else {
        # Alternate UAC credentials remain unauthorized in the public API. Run
        # just these fixed installer operations as SYSTEM, in a private
        # work directory; no parameters, credentials or arbitrary command path.
        $taskId=[Guid]::NewGuid().ToString('N')
        $taskName='Wayrill-Installer-'+$taskId
        $taskWork=Join-Path $env:ProgramData ('Wayrill\installer-'+$taskId)
        New-Item -ItemType Directory -Path $taskWork | Out-Null
        $taskAcl=[Security.AccessControl.DirectorySecurity]::new()
        $taskAcl.SetAccessRuleProtection($true,$false)
        $taskAcl.SetOwner([Security.Principal.SecurityIdentifier]::new('S-1-5-18'))
        foreach($taskPrincipal in @('S-1-5-18','S-1-5-32-544')) {
            $taskAcl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new([Security.Principal.SecurityIdentifier]::new($taskPrincipal),[Security.AccessControl.FileSystemRights]::FullControl,([Security.AccessControl.InheritanceFlags]::ContainerInherit -bor [Security.AccessControl.InheritanceFlags]::ObjectInherit),[Security.AccessControl.PropagationFlags]::None,[Security.AccessControl.AccessControlType]::Allow))
        }
        Set-Acl -LiteralPath $taskWork -AclObject $taskAcl
        $taskScript=Join-Path $taskWork 'call.ps1'
        $taskOutput=Join-Path $taskWork 'result.json'
        $taskSource=@'
param([ValidateSet('service.status','service.activity','system.capture.get','core.stop','core.stopForUpgrade','core.prepareUpgrade')][string]$Method)
$ErrorActionPreference='Stop'
$taskText=(& (Join-Path $env:ProgramFiles 'Wayrill\Service\wayrillctl.exe') call $Method | Out-String)
$taskExit=$LASTEXITCODE
[ordered]@{exitCode=$taskExit;text=$taskText} | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $PSScriptRoot 'result.tmp') -Encoding UTF8
Move-Item -LiteralPath (Join-Path $PSScriptRoot 'result.tmp') -Destination (Join-Path $PSScriptRoot 'result.json')
'@
        Set-Content -LiteralPath $taskScript -Value $taskSource -Encoding UTF8
        $taskRegistered=$false
        try {
            $taskAction=New-ScheduledTaskAction -Execute (Join-Path $env:WINDIR 'System32\WindowsPowerShell\v1.0\powershell.exe') -Argument ('-NoProfile -NonInteractive -ExecutionPolicy Bypass -File "'+$taskScript+'" -Method '+$Method)
            $taskPrincipal=New-ScheduledTaskPrincipal -UserId 'SYSTEM' -LogonType ServiceAccount -RunLevel Highest
            $taskSettings=New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
            Register-ScheduledTask -TaskName $taskName -Action $taskAction -Principal $taskPrincipal -Settings $taskSettings | Out-Null
            $taskRegistered=$true
            Start-ScheduledTask -TaskName $taskName
            $taskStarted=$false
            $taskStartDeadline=[DateTime]::UtcNow.AddSeconds(30)
            do {
                $taskState=(Get-ScheduledTask -TaskName $taskName).State
                if ($taskState -eq 'Running') { $taskStarted=$true }
                if ((Test-Path -LiteralPath $taskOutput) -and $taskState -ne 'Running') { break }
                if ($taskStarted -and $taskState -ne 'Running') { throw 'The installer service command ended without a result.' }
                if (-not $taskStarted -and [DateTime]::UtcNow -ge $taskStartDeadline) { throw 'The installer service task did not start.' }
                # The CLI bounds transport inactivity and follows correlated
                # native progress. Do not kill it at an arbitrary total duration.
                Start-Sleep -Milliseconds 200
            } while ($true)
            if (-not (Test-Path -LiteralPath $taskOutput) -or (Get-ScheduledTask -TaskName $taskName).State -eq 'Running') { throw 'The installer could not complete its service handoff. Existing files were preserved.' }
            $taskReply=Get-Content -LiteralPath $taskOutput -Raw -Encoding UTF8 | ConvertFrom-Json
            $taskText=$taskReply.text
            $taskExit=$taskReply.exitCode
        } finally {
            # Never terminate an in-flight restore, or remove its work files.
            if (-not $taskRegistered -or (Get-ScheduledTask -TaskName $taskName).State -ne 'Running') {
                if ($taskRegistered) { Unregister-ScheduledTask -TaskName $taskName -Confirm:$false }
                Remove-Item -LiteralPath $taskWork -Recurse -Force
            }
        }
    }
    try { $taskReply=$taskText | ConvertFrom-Json } catch { throw 'The service returned an unreadable installer response.' }
    if ($taskExit -ne 0 -or -not $taskReply.ok) { throw ("Service handoff failed ($($taskReply.error.code)): $($taskReply.error.message)") }
    return $taskReply.result
}
function Get-WayrillDesktopProcess([string]$OwnerSid,[string]$Tool='Desktop') {
    $taskBinary=switch($Tool) {
        'Aquifer' { 'Aquifer\wayrill-aquifer.exe' }
        'Pool' { 'Pool\wayrill-pool.exe' }
        default { 'Wayrill.exe' }
    }
    $taskPath=Join-Path (Join-Path $env:ProgramFiles 'Wayrill') $taskBinary
    $taskName=Split-Path $taskPath -Leaf
    $taskSession=[Diagnostics.Process]::GetCurrentProcess().SessionId
    foreach($taskInstance in @(Get-CimInstance Win32_Process -Filter "Name='$taskName'" | Where-Object ExecutablePath -EQ $taskPath)) {
        $taskOwner=(Invoke-CimMethod -InputObject $taskInstance -MethodName GetOwnerSid).Sid
        if ($taskOwner -ne $OwnerSid -or $taskInstance.SessionId -ne $taskSession) { throw "$taskName is open in another desktop session. Close it there before installing or removing it." }
        Get-Process -Id $taskInstance.ProcessId -ErrorAction SilentlyContinue
    }
}
function Get-WayrillDesktopId([string]$OwnerSid,[string]$Tool) {
    $taskDesktopId='closed'
    foreach($taskProcess in @(Get-WayrillDesktopProcess $OwnerSid $Tool)) {
        try {
            if (-not $taskProcess.HasExited) { $taskDesktopId=$taskProcess.Id.ToString() }
        } finally { $taskProcess.Dispose() }
    }
    return $taskDesktopId
}
function Wait-WayrillTool([string]$OwnerSid,[string]$Tool,[int]$ProcessId) {
    foreach($taskProcess in @(Get-WayrillDesktopProcess $OwnerSid $Tool)) {
        try {
            if ($taskProcess.Id -eq $ProcessId -and -not $taskProcess.WaitForExit(45000)) {
                throw "Wayrill $Tool could not close. Finish active operations, save your work, close open editors, then retry setup."
            }
        } finally { $taskProcess.Dispose() }
    }
}
function Close-WayrillDesktop([string]$OwnerSid,[switch]$SilentDesktop) {
    $taskPath=Join-Path $env:ProgramFiles 'Wayrill\Wayrill.exe'
    foreach($taskProcess in @(Get-WayrillDesktopProcess $OwnerSid)) {
        try {
            # Hidden tray windows have no MainWindowHandle. The single-instance
            # activation requests a saved exit in the existing owner's session.
            # Older installations still use their original WM_CLOSE workflow.
            $taskVersion=[Diagnostics.FileVersionInfo]::GetVersionInfo($taskPath)
            if ([Version]::new($taskVersion.FileMajorPart,$taskVersion.FileMinorPart,$taskVersion.FileBuildPart) -ge [Version]'0.29.38') {
                $taskArguments=if ($SilentDesktop) { '--exit --silent' } else { '--exit' }
                $taskActivation=Start-Process -FilePath $taskPath -ArgumentList $taskArguments -PassThru -WindowStyle Hidden
                $taskActivation.Dispose()
            } elseif (-not $taskProcess.CloseMainWindow()) {
                $taskProcess.Refresh()
                if (-not $taskProcess.HasExited) { throw "Wayrill (PID $($taskProcess.Id)) could not receive a close request. Close its open dialog or window before retrying setup." }
            }
            if (-not $taskProcess.WaitForExit(90000)) {
                throw "Wayrill (PID $($taskProcess.Id)) did not finish saving and closing. Check its window for a save error or close-recovery prompt, then retry setup. No files were replaced."
            }
        } finally { $taskProcess.Dispose() }
    }
}
function Assert-WayrillRecoveryComplete {
    foreach($taskJournal in @('proxy-lease.json','traffic-settings-leases.json','tun-sharing-lease.json')) {
        if (Test-Path -LiteralPath (Join-Path $env:ProgramData ('Wayrill\'+$taskJournal))) {
            throw "Windows settings recovery remains pending ($taskJournal). Resolve it in Wayrill before changing the installed files."
        }
    }
}
function Stop-WayrillInstalledService([switch]$RecoveringInstallation) {
    $taskOriginalMode=(Get-CimInstance Win32_Service -Filter "Name='WayrillService'").StartMode
    # Prevent failure-action restarts of the old executable during replacement,
    # including an older service repeatedly failing profile initialization.
    & sc.exe config WayrillService start= disabled | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Could not suspend service restarts during installation.' }
    try {
        $taskController=Get-Service -Name WayrillService
        if ($taskController.Status -ne 'Stopped') {
            try { $taskController.Stop() }
            catch {
                $taskController.Refresh()
                if ($taskController.Status -notin @('StartPending','StopPending','Stopped')) { throw }
            }
            $taskController.WaitForStatus('Stopped',[TimeSpan]::FromSeconds(180))
        }
        if (-not $RecoveringInstallation) { Assert-WayrillRecoveryComplete }
    } catch {
        $taskFailure=$_
        $taskMode=switch($taskOriginalMode){'Auto'{'auto'};'Manual'{'demand'};default{'disabled'}}
        & sc.exe config WayrillService start= $taskMode | Out-Null
        throw $taskFailure
    }
}
function Test-WayrillRetiredRuntime($Snapshot) {
    # A failed, fully retired runtime must remain upgradeable. Live capture,
    # adapter handles, FakeDNS and Windows setting leases still require Stop.
    return $null -ne $Snapshot -and
        $Snapshot.core.state -in @('stopped','failed') -and
        -not $Snapshot.core.pid -and
        $Snapshot.tun.state -eq 'stopped' -and
        -not $Snapshot.tun.pid -and -not $Snapshot.tun.keeperPid -and
        -not $Snapshot.tun.sharedPid -and -not $Snapshot.tun.interfaceIndex -and
        (-not $Snapshot.capture -or ($Snapshot.capture.state -eq 'stopped' -and -not $Snapshot.capture.firewallRecoveryPending)) -and -not $Snapshot.fakeDns -and
        $Snapshot.tun.sharing.managed -eq $false -and
        $Snapshot.tun.sharing.recoveryPending -eq $false -and
        $Snapshot.systemProxy.managed -eq $false -and
        $Snapshot.systemCapture.managed -eq $false
}
function Invoke-WayrillUpgradeHelper([string]$Argument) {
    $taskRepair=Join-Path $PSScriptRoot 'upgrade-protection.exe'
    $taskManifestPath=Join-Path $PSScriptRoot 'installer-manifest.json'
    if (-not (Test-Path -LiteralPath $taskRepair) -or -not (Test-Path -LiteralPath $taskManifestPath)) { return $false }
    $taskManifest=Get-Content -LiteralPath $taskManifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
    $taskExpected=@($taskManifest.files | Where-Object path -EQ 'wayrill-service.exe')
    if ($taskExpected.Count -ne 1 -or (Get-FileHash -LiteralPath $taskRepair).Hash -ne $taskExpected[0].sha256) { throw 'Upgrade protection helper integrity check failed. Routing was preserved.' }
    & $taskRepair $Argument
    if ($LASTEXITCODE -ne 0) { throw 'Upgrade protection could not be armed. Routing and installed files were preserved.' }
    return $true
}
function Initialize-WayrillUpgradeProtection { Invoke-WayrillUpgradeHelper '--prepare-upgrade-protection' }
function Initialize-WayrillSharingProtection {
    if (-not (Invoke-WayrillUpgradeHelper '--prepare-sharing-upgrade')) { throw 'The sharing protection helper is missing. Routing and installed files were preserved.' }
}
function Stop-WayrillRouting([string]$OwnerSid,[switch]$ForUpgrade) {
    $taskMethod='core.stop'
    if ($ForUpgrade) {
        Initialize-WayrillSharingProtection
        $taskCurrent=Invoke-WayrillInstallerApi -Method service.status -OwnerSid $OwnerSid
        if ($null -ne $taskCurrent.appProtection) { $taskMethod='core.stopForUpgrade' }
    }
    try { $taskState=Invoke-WayrillInstallerApi -Method $taskMethod -OwnerSid $OwnerSid }
    catch {
        $taskFailure=$_
        # A failure in unused retained-adapter bookkeeping must not prevent
        # installing its repair. Observe once; never retry or force-kill Stop.
        $taskState=Invoke-WayrillInstallerApi -Method service.status -OwnerSid $OwnerSid
        if ($ForUpgrade -and $taskMethod -eq 'core.stopForUpgrade' -and
            $taskState.appProtection.phase -eq 'upgrade' -and
            $taskState.appProtection.error.code -eq 'APP_PROTECTION' -and
            [Version]$taskState.serviceVersion -le [Version]'0.31.18') {
            # Older services cannot arm protection for a removed executable and
            # leave Upgrade recorded after failure. The new installer can arm
            # that same saved list, then ask the old service to retire while its
            # Upgrade phase retains the persistent barrier. No target is skipped.
            if (Initialize-WayrillUpgradeProtection) {
                $taskState=Invoke-WayrillInstallerApi -Method core.stop -OwnerSid $OwnerSid
            }
        }
        if (-not (Test-WayrillRetiredRuntime $taskState)) { throw $taskFailure }
    }
    if (-not (Test-WayrillRetiredRuntime $taskState)) { throw 'Routing has not fully stopped. Installed files were preserved.' }
    Assert-WayrillRecoveryComplete
}
function Get-WayrillProfileHash {
    $profilePath=Join-Path $env:ProgramData 'Wayrill\profile.json'
    if(Test-Path -LiteralPath $profilePath) { (Get-FileHash -LiteralPath $profilePath -Algorithm SHA256).Hash.ToLowerInvariant() }
}
function Assert-WayrillProfileHash($Intent) {
    if ($Intent.profileSha256 -cne (Get-WayrillProfileHash)) { throw 'The applied configuration changed during preparation. Retry the installer.' }
}
function Read-WayrillPendingUpgrade($taskResume,$taskOwner) {
  if (Test-Path -LiteralPath $taskResume) {
   # Retry a failed file-copy/install step without discarding the protected
   # handoff. The new service still validates every field and settings version.
   $taskPending=Get-Content -LiteralPath $taskResume -Raw -Encoding UTF8 | ConvertFrom-Json
   if ($taskPending.phase -eq 'retrying') { $taskPending=$taskPending.intent }
   if ($taskPending.phase -ne 'completed') {
    Assert-WayrillProfileHash $taskPending
    if ($taskPending.version -ne 1 -or $taskPending.ownerSid -ne $taskOwner -or $taskPending.transactionId -notmatch '^[a-f0-9]{32}$') { throw 'The pending upgrade handoff does not match this installation. Its profile and installed files were preserved.' }
    return $taskPending
   }
  }
}
# Older services lack the atomic preparation command. Keep the compatibility
# snapshot and old WinHTTP translation confined to this path.
function Invoke-WayrillLegacyPreparation($taskBefore,$taskOwner,$taskResume,$InstallerPid) {
    $taskCapture=Invoke-WayrillInstallerApi -Method system.capture.get -OwnerSid $taskOwner
    if ($taskBefore.core.state -notin @('running','stopped','failed') -or $taskBefore.config.revision -ne $taskCapture.revision) { throw 'The runtime is not ready for an upgrade. Wait for its current operation to finish.' }
    $taskBindings=@($taskCapture.rows | Where-Object { $_.managed -and $_.request } | ForEach-Object {
     $taskBinding=$_.request
     if ($_.restoreVersion) { $taskBinding.expectedVersion=$_.restoreVersion }
     $taskBinding
    })
    $taskIntent=Read-WayrillPendingUpgrade $taskResume $taskOwner
    $taskPendingBindings=@()
    if ($taskIntent) {
        if ($taskIntent.revision -ne $taskCapture.revision) { throw 'The pending upgrade belongs to another configuration.' }
        $taskProfileHash=$taskIntent.profileSha256
        $taskId=$taskIntent.transactionId
        # Only held channels will be restored by Stop. Preserve the original
        # comparison value of every channel that is still awaiting recovery.
        $taskPendingBindings=@($taskIntent.settings | Where-Object { $_ -and $_.channel -notin $taskBindings.channel })
    } else {
        $taskProfileHash=Get-WayrillProfileHash
        $taskId=[Guid]::NewGuid().ToString('N')
    }
    $taskRouting=Get-WayrillUpgradeRouting $taskBefore $taskIntent
    $taskIntent=[ordered]@{version=1;transactionId=$taskId;ownerSid=$taskOwner;revision=$taskBefore.config.revision;profileSha256=$taskProfileHash;resumeRouting=$taskRouting.resume;settings=$taskBindings+$taskPendingBindings}
    if ($taskRouting.bootPending) { $taskIntent.bootPending=$true }
    # Write intent before retirement. A canceled installer must not lose the
    # information needed to resume routing and its protected applications.
    if ($InstallerPid) { Set-WayrillInstallerRecoveryPhase $InstallerPid $taskOwner 'replacing' }
    Save-WayrillUpgradeHandoff $taskIntent $taskResume
    Stop-WayrillRouting -OwnerSid $taskOwner -ForUpgrade
    $taskAfter=Invoke-WayrillInstallerApi -Method system.capture.get -OwnerSid $taskOwner
    if ($taskAfter.revision -ne $taskBefore.config.revision) { throw 'The applied configuration changed during preparation. Retry the installer.' }
    foreach($taskBinding in $taskBindings) {
     $taskRow=@($taskAfter.rows | Where-Object channel -EQ $taskBinding.channel)
     if ($taskRow.Count -ne 1 -or -not $taskRow[0].supported -or $taskRow[0].managed -or $taskRow[0].conflict) { throw 'The previous proxy assignment cannot be safely resumed.' }
     if ($taskBinding.expectedVersion -and $taskBinding.expectedVersion -cne $taskRow[0].version -and
         @($taskCapture.rows | Where-Object { $_.channel -eq $taskBinding.channel -and $_.restoreVersion }).Count) {
      throw 'A Windows proxy assignment changed during preparation. External changes were preserved.'
     }
     $taskBinding.expectedVersion=$taskRow[0].version
     # Older services exposed classic WinHTTP as the machine scope on Windows 10.
     if ($taskBinding.channel -eq 'winhttpMachine' -and -not $taskRow[0].advancedSupported) { $taskBinding.channel='winhttpLegacy' }
    }
    Assert-WayrillProfileHash $taskIntent
    Save-WayrillUpgradeHandoff $taskIntent $taskResume
    return $taskIntent
}
function Get-WayrillUpgradeRouting($Snapshot,$Pending) {
    if ($Snapshot.core.state -eq 'running' -or $Snapshot.recovery.desiredState -eq 'running') {
        return @{resume=$true;bootPending=($Snapshot.recovery.bootPending -eq $true)}
    }
    return @{resume=($Pending.resumeRouting -eq $true);bootPending=($Pending.bootPending -eq $true)}
}
function Save-WayrillUpgradeHandoff($Intent,[string]$Path) {
    $taskTemporary=$Path+'.tmp'
    $taskBytes=[Text.Encoding]::UTF8.GetBytes(($Intent | ConvertTo-Json -Depth 20))
    $taskStream=[IO.File]::Open($taskTemporary,'Create','Write','None')
    try { $taskStream.Write($taskBytes,0,$taskBytes.Length); $taskStream.Flush($true) }
    finally { $taskStream.Dispose() }
    Protect-WayrillInstallerFile $taskTemporary
    if ([IO.File]::Exists($Path)) { [IO.File]::Replace($taskTemporary,$Path,[NullString]::Value) }
    else { [IO.File]::Move($taskTemporary,$Path) }
}

function Get-WayrillUpgradeResult([string]$Path,[string]$Transaction,[string]$ServiceVersion) {
    if (-not (Test-Path -LiteralPath $Path)) { return }
    $taskHandoff=Get-Content -LiteralPath $Path -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($taskHandoff.phase -in @('retrying','completed') -and
        $taskHandoff.result.transactionId -eq $Transaction -and
        $taskHandoff.result.serviceVersion -eq $ServiceVersion) {
        $taskHandoff.result
    }
}
