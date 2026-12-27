param([ValidateSet('DesktopProcess','WaitTool','Prepare','Install','Uninstall')][string]$Action,[string]$PreviousManifest,[string]$LogPath,[int]$InstallerPid,[switch]$SilentDesktop,[ValidateSet('Desktop','Aquifer','Pool')][string]$Tool='Desktop',[int]$ProcessId)
$ErrorActionPreference='Stop'
if ($LogPath) {
 # NSIS reads this fixed UTF-16LE boundary. Do not send localized PowerShell
 # warnings/errors through nsExec's ANSI/OEM stdout decoder.
 $taskLog=[IO.StreamWriter]::new($LogPath,$false,[Text.Encoding]::Unicode)
 $taskExit=0
 try {
 & $PSCommandPath -Action $Action -PreviousManifest $PreviousManifest -InstallerPid $InstallerPid -SilentDesktop:$SilentDesktop -Tool $Tool -ProcessId $ProcessId *>&1 |
   Out-String -Stream | ForEach-Object { $taskLog.WriteLine($_) }
 } catch {
  $taskLog.WriteLine($_.Exception.Message)
  $taskExit=1
 } finally { $taskLog.Dispose() }
 exit $taskExit
}
. (Join-Path $PSScriptRoot 'Installer-Lifecycle.ps1')
. (Join-Path $PSScriptRoot 'Installer-Recovery.ps1')
. (Join-Path $PSScriptRoot 'Package-Files.ps1')
$taskRoot=Join-Path $env:ProgramFiles 'Wayrill'
$taskTarget=Join-Path $taskRoot 'Service'
$taskSession=[Diagnostics.Process]::GetCurrentProcess().SessionId
$taskShells=@(Get-CimInstance Win32_Process -Filter "Name='explorer.exe'" | Where-Object { $_.SessionId -eq $taskSession -and $_.ExecutablePath -eq (Join-Path $env:WINDIR 'explorer.exe') })
$taskOwners=@($taskShells | ForEach-Object { (Invoke-CimMethod -InputObject $_ -MethodName GetOwnerSid).Sid } | Sort-Object -Unique)
if ($taskOwners.Count -ne 1 -or $taskSession -eq 0) { throw 'Install from the intended user desktop.' }
$taskOwner=$taskOwners[0]
if ($taskOwner -notmatch '^S-1-(5-21|12-1)-[0-9-]+$') { throw 'Cannot identify the interactive owner.' }
if ($Action -eq 'DesktopProcess' -and $Tool -eq 'Desktop') { Get-WayrillDesktopId $taskOwner $Tool; return }
foreach($taskDir in @($taskRoot,(Join-Path $env:ProgramData 'Wayrill'))) {
 if (Test-Path -LiteralPath $taskDir) {
  if ((Get-Item -LiteralPath $taskDir -Force).Attributes -band [IO.FileAttributes]::ReparsePoint -or @(Get-ChildItem -LiteralPath $taskDir -Recurse -Force | Where-Object { $_.Attributes -band [IO.FileAttributes]::ReparsePoint }).Count) { throw 'Installation directories contain a reparse point.' }
 }
}
if ($Action -eq 'DesktopProcess') { Get-WayrillDesktopId $taskOwner $Tool; return }
if ($Action -eq 'WaitTool') { Wait-WayrillTool $taskOwner $Tool $ProcessId; return }
$taskService=Get-CimInstance Win32_Service -Filter "Name='WayrillService'"
if($taskService -and $taskService.PathName -ne ('"'+$taskTarget+'\wayrill-service.exe" --owner-sid '+$taskOwner)) { throw 'An existing service belongs to a different installation or user.' }
$taskInstallerLock=Lock-WayrillInstallerRecovery
try {
if ($Action -ne 'Install' -and (Read-WayrillInstallerRecovery)) { throw 'An interrupted Wayrill installation is awaiting recovery. Retry after recovery completes.' }
switch($Action) {
 'Prepare' {
  if ($taskService -and $InstallerPid) { Start-WayrillInstallerRecovery $InstallerPid $taskOwner $taskService }
  Invoke-WayrillWithoutCompanion -Path (Join-Path $taskTarget 'wayrill-companion.exe') -OwnerSid $taskOwner -Action {
  Close-WayrillDesktop $taskOwner -SilentDesktop:$SilentDesktop
  $taskResume=Join-Path $env:ProgramData 'Wayrill\upgrade-resume.json'
  $taskTransactionId=$null
  $taskBefore=if ($taskService -and (Get-Service WayrillService).Status -eq 'Running') {
   Invoke-WayrillInstallerApi -Method service.status -OwnerSid $taskOwner
  }
  if ($taskBefore -and $taskBefore.canPrepareUpgrade -and $InstallerPid) {
   $taskTransactionId=[Guid]::NewGuid().ToString('N')
   Set-WayrillInstallerRecoveryPhase $InstallerPid $taskOwner 'replacing' $taskBefore.instanceId $taskTransactionId
   $taskReceipt=Invoke-WayrillInstallerApi -Method core.prepareUpgrade -OwnerSid $taskOwner
   if ($taskReceipt.transactionId -cne $taskTransactionId) { throw 'Unexpected service retirement receipt.' }
  } elseif ($taskBefore) {
   $taskIntent=Invoke-WayrillLegacyPreparation $taskBefore $taskOwner $taskResume $InstallerPid
   $taskTransactionId=$taskIntent.transactionId
  } elseif ($taskService -and $InstallerPid) {
   Set-WayrillInstallerRecoveryPhase $InstallerPid $taskOwner 'replacing'
  }
  if ($taskService) { Stop-WayrillInstalledService }
  Assert-WayrillRecoveryComplete
  # An explicit Stop may have canceled the handoff. Never recreate it from
  # an earlier observation after the service has shut down.
  $taskIntent=Read-WayrillPendingUpgrade $taskResume $taskOwner
  if ($taskIntent) {
   if (-not $taskService -or ($taskTransactionId -and $taskTransactionId -cne $taskIntent.transactionId)) { throw 'Unexpected pending upgrade transaction.' }
   Set-Content -LiteralPath (Join-Path $PSScriptRoot 'upgrade-transaction.txt') -Value $taskIntent.transactionId -Encoding ASCII
  }
  $taskPriorManifest=Join-Path $taskTarget 'manifest.json'
  if (Test-Path -LiteralPath $taskPriorManifest) { Copy-Item -LiteralPath $taskPriorManifest -Destination (Join-Path $PSScriptRoot 'previous-manifest.json') }
  }
 }
 'Install' {
  $taskRecovery=Read-WayrillInstallerRecovery
  if ($taskRecovery -and ($taskRecovery.installerPid -ne $InstallerPid -or $taskRecovery.ownerSid -ne $taskOwner -or
       -not (Test-WayrillInstallerAlive $taskRecovery) -or $taskRecovery.phase -ne 'replacing')) {
   throw 'Installer recovery does not belong to this setup process.'
  }
  $taskRecoveryPid=if($taskRecovery){$InstallerPid}else{0}
  foreach($taskKind in @('geoip','geosite')) {
   $taskOld=Join-Path $taskTarget ('xray\russian-'+$taskKind+'.dat')
   $taskNew=Join-Path $taskTarget ('xray\ru-'+$taskKind+'.dat')
   if(Test-Path -LiteralPath $taskOld) {
    if(-not(Test-Path -LiteralPath $taskNew) -or (Get-Item -LiteralPath $taskOld).LastWriteTimeUtc -gt (Get-Item -LiteralPath $taskNew).LastWriteTimeUtc) {
     Copy-Item -LiteralPath $taskOld -Destination $taskNew -Force
     if((Get-FileHash -LiteralPath $taskOld).Hash -ne (Get-FileHash -LiteralPath $taskNew).Hash) { throw 'Resource rename verification failed.' }
    }
   }
  }
  $taskTransaction=if($PreviousManifest){Join-Path (Split-Path $PreviousManifest -Parent) 'upgrade-transaction.txt'}else{''}
  $taskTransactionId=if($taskTransaction -and (Test-Path -LiteralPath $taskTransaction)){(Get-Content -LiteralPath $taskTransaction -Raw).Trim()}else{''}
  & (Join-Path $taskTarget 'scripts\Install-Service.ps1') -OwnerSid $taskOwner -UpgradeTransaction $taskTransactionId -RecoveryInstallerPid $taskRecoveryPid
  if ($taskRecovery) { Remove-WayrillInstallerRecovery }
  foreach ($taskKind in @('geoip','geosite')) {
   $taskOld=Join-Path $taskTarget ('xray\russian-'+$taskKind+'.dat')
   if (Test-Path -LiteralPath $taskOld) { Remove-Item -LiteralPath $taskOld -Force -ErrorAction SilentlyContinue }
  }
  if ($PreviousManifest -and (Test-Path -LiteralPath $PreviousManifest)) {
   try {
    $taskCleanup=Remove-WayrillObsoletePackageFiles -Target $taskTarget -PreviousManifest $PreviousManifest -CurrentManifest (Join-Path $taskTarget 'manifest.json')
    Write-Output ("Obsolete package files removed: "+$taskCleanup.removed+"; modified or locked files preserved: "+$taskCleanup.preserved)
   } catch { Write-Warning 'Previous package cleanup was skipped. The installed service remains available.' }
  }
 }
 'Uninstall' { & (Join-Path $taskTarget 'scripts\Uninstall-Service.ps1') }
}
} finally {
 if ($taskInstallerLock) { $taskInstallerLock.Dispose() }
}
