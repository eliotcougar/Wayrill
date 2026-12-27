$ErrorActionPreference='Stop'
. (Join-Path (Split-Path -Parent $PSScriptRoot) 'service\scripts\Installer-Lifecycle.ps1')
$script:checks=0
function Assert($condition,$message){if(-not $condition){throw $message};$script:checks++}
function Retired{
 @{core=@{state='failed';pid=$null};tun=@{state='stopped';pid=$null;keeperPid=$null;sharedPid=$null;interfaceIndex=$null;sharing=@{managed=$false;recoveryPending=$false}};capture=@{state='stopped'};fakeDns=$null;systemProxy=@{managed=$false};systemCapture=@{managed=$false}}
}
$s=Retired;Assert (Test-WayrillRetiredRuntime $s) 'Retired failed runtime must allow repair'
$s.core.state='stopped';Assert (Test-WayrillRetiredRuntime $s) 'Stopped runtime must allow upgrade'
foreach($state in @('running','starting','stopping')){$s=Retired;$s.core.state=$state;Assert (-not (Test-WayrillRetiredRuntime $s)) "Must refuse $state"}
foreach($field in @('pid','keeperPid','sharedPid','interfaceIndex')){$s=Retired;$s.tun[$field]=12;Assert (-not (Test-WayrillRetiredRuntime $s)) "Must refuse retained $field"}
$s=Retired;$s.core.pid=11;Assert (-not (Test-WayrillRetiredRuntime $s)) 'Live core must block upgrade'
$s=Retired;$s.capture.state='running';Assert (-not (Test-WayrillRetiredRuntime $s)) 'Live WinDivert must block upgrade'
$s=Retired;$s.capture.firewallRecoveryPending=$true;Assert (-not (Test-WayrillRetiredRuntime $s)) 'Pending legacy firewall recovery must block upgrade'
$s=Retired;$s.Remove('capture');Assert (Test-WayrillRetiredRuntime $s) 'Service without legacy capture can prove retirement'
$s=Retired;$s.tun.state='running';Assert (-not (Test-WayrillRetiredRuntime $s)) 'Live TUN must block upgrade'
$s=Retired;$s.fakeDns=@{state='ready'};Assert (-not (Test-WayrillRetiredRuntime $s)) 'Retained FakeDNS must block upgrade'
foreach($field in @('managed','recoveryPending')){$s=Retired;$s.tun.sharing[$field]=$true;Assert (-not (Test-WayrillRetiredRuntime $s)) "Must refuse sharing $field"}
foreach($field in @('systemProxy','systemCapture')){$s=Retired;$s[$field].managed=$true;Assert (-not (Test-WayrillRetiredRuntime $s)) "Must refuse $field lease"}
Assert (-not (Test-WayrillRetiredRuntime @{})) 'Incomplete snapshots must not prove retirement'
$script:state=Retired;$script:calls=@();$script:journalChecks=0
function Invoke-WayrillInstallerApi($Method,$OwnerSid){$script:calls+=$Method;if($Method -eq 'core.stop'){throw 'Old retained-adapter error'};$script:state}
function Assert-WayrillRecoveryComplete{$script:journalChecks++}
Stop-WayrillRouting 'owner'
Assert (($script:calls -join ',') -eq 'core.stop,service.status') 'Stop may be observed once but never replayed'
Assert ($script:journalChecks -eq 1) 'Durable journal check must still run'
$script:state.tun.sharing.recoveryPending=$true;$script:calls=@();$caught=$false
try{Stop-WayrillRouting 'owner'}catch{$caught=$_.Exception.Message -eq 'Old retained-adapter error'}
Assert $caught 'Preserve initial error while recovery remains pending'
Assert ($script:journalChecks -eq 1) 'Unsafe snapshot must not pass cleanup'
$script:old=@{serviceVersion='0.31.18';core=@{state='running'};appProtection=@{phase='upgrade';error=@{code='APP_PROTECTION'}}}
$script:armed=$false;$script:repairWorks=$true
function Initialize-WayrillSharingProtection { $script:sharingArmed=$true }
$script:sharingArmed=$false
function Initialize-WayrillUpgradeProtection { $script:armed=$script:repairWorks; return $script:armed }
function Invoke-WayrillInstallerApi($Method,$OwnerSid){
 $script:calls+=$Method
 switch($Method){
  'service.status' {return $script:old}
  'core.stopForUpgrade' {Assert $script:sharingArmed 'Sharing must be protected before the old service retires';throw 'Missing protected application'}
  'core.stop' {Assert $script:armed 'Must arm the replacement barrier before retirement';return (Retired)}
 }
}
$script:calls=@();Stop-WayrillRouting 'owner' -ForUpgrade
Assert (($script:calls -join ',') -eq 'service.status,core.stopForUpgrade,service.status,core.stop') 'Old-service recovery must arm before explicit retirement'
$script:old.core.state='failed';$script:old.tun=@{state='running';sharedPid=12};$script:calls=@();$script:sharingArmed=$false
Stop-WayrillRouting 'owner' -ForUpgrade
Assert ($script:sharingArmed -and 'core.stop' -in $script:calls) 'A failed runtime with surviving helpers must still pass protected retirement'
$script:repairWorks=$false;$script:calls=@();$caught=$false
try{Stop-WayrillRouting 'owner' -ForUpgrade}catch{$caught=$_.Exception.Message -eq 'Missing protected application'}
Assert $caught 'Failed barrier repair must preserve the original failure'
Assert ('core.stop' -notin $script:calls) 'Failed barrier repair must never retire routing'
$script:old.serviceVersion='0.31.19';$script:repairWorks=$true;$script:calls=@();$caught=$false
try{Stop-WayrillRouting 'owner' -ForUpgrade}catch{$caught=$_.Exception.Message -eq 'Missing protected application'}
Assert $caught 'Current coordinators must use their own lifecycle'
Assert ('core.stop' -notin $script:calls) 'Do not bypass the current coordinator protection contract'
function Initialize-WayrillSharingProtection { throw 'Sharing protection unavailable' }
$script:calls=@();$caught=$false
try{Stop-WayrillRouting 'owner' -ForUpgrade}catch{$caught=$_.Exception.Message -eq 'Sharing protection unavailable'}
Assert $caught 'An unavailable sharing barrier must abort the upgrade'
Assert ($script:calls.Count -eq 0) 'No old-service command may run before sharing protection succeeds'
$handoff=Join-Path ([IO.Path]::GetTempPath()) ('wayrill-upgrade-'+[Guid]::NewGuid().ToString('N')+'.json')
function Protect-WayrillInstallerFile([string]$Path) {}
try {
    $id='a'*32
    $boot=Get-WayrillUpgradeRouting @{core=@{state='failed'};recovery=@{desiredState='running';bootPending=$true}} $null
    Assert ($boot.resume -and $boot.bootPending) 'A pending boot start remains conditional in the handoff'
    $retired=Get-WayrillUpgradeRouting (Retired) @{resumeRouting=$true;bootPending=$true}
    Assert ($retired.resume -and $retired.bootPending) 'Retry after retirement preserves boot authorization'
    $running=Get-WayrillUpgradeRouting @{core=@{state='running'};recovery=@{desiredState='running'}} @{resumeRouting=$true;bootPending=$true}
    Assert ($running.resume -and -not $running.bootPending) 'Current established routing supersedes pending boot authorization'
    Save-WayrillUpgradeHandoff @{version=1;transactionId=$id} $handoff
    Assert (-not (Get-WayrillUpgradeResult $handoff $id '1.0')) 'A prepared handoff must not be read as a result'
    $result=@{transactionId=$id;serviceVersion='1.0';ok=$false;error=@{code='SETTINGS_CONFLICT'}}
    Save-WayrillUpgradeHandoff @{phase='retrying';result=$result;intent=@{version=1;transactionId=$id}} $handoff
    Assert ((Get-WayrillUpgradeResult $handoff $id '1.0').error.code -eq 'SETTINGS_CONFLICT') 'An interrupted resumption must still report the failure to setup'
    $result.ok=$true
    $result.error=$null
    Save-WayrillUpgradeHandoff @{phase='completed';result=$result} $handoff
    Assert ((Get-WayrillUpgradeResult $handoff $id '1.0').ok) 'Setup must still read completion after a restart'
    Assert (-not (Get-WayrillUpgradeResult $handoff $id '2.0')) 'Setup must reject receipts from other versions'
    Assert (-not (Get-WayrillUpgradeResult $handoff ('b'*32) '1.0')) 'Setup must reject receipts from other transactions'
    # A previous installer reclaimed one channel. A different channel was
    # edited externally before the retry and must retain its original guard.
    & {
        $before=@{core=@{state='stopped'};config=@{revision=4}}
        $held=@{channel='envUser';managed=$true;restoreVersion='original';request=@{channel='envUser';expectedVersion='active'}}
        $external=@{channel='envMachine';supported=$true;version='external'}
        $snapshot=@{revision=4;rows=@($held,$external)}
        function Get-WayrillProfileHash { $snapshot.hash }
        function Invoke-WayrillInstallerApi { $snapshot }
        function Stop-WayrillRouting([string]$OwnerSid,[switch]$ForUpgrade) {
            $snapshot.rows=@(@{channel='envUser';supported=$true;version='original'},$external)
        }
        $snapshot.hash='saved'
        $pending=@{version=1;transactionId=$id;revision=4;ownerSid='owner';profileSha256='saved';resumeRouting=$true
            settings=@(@{channel='envUser';expectedVersion='original'},@{channel='envMachine';expectedVersion='untouched'})}
        Save-WayrillUpgradeHandoff $pending $handoff
        foreach ($attempt in 1,2) {
            $null=Invoke-WayrillLegacyPreparation $before 'owner' $handoff 0
            $saved=Read-WayrillPendingUpgrade $handoff 'owner'
            Assert ($saved.settings.Count -eq 2 -and ($saved.settings | Where-Object channel -EQ 'envMachine').expectedVersion -eq 'untouched') 'Retry must retain unrestored proxy assignments without adopting external edits'
        }
        $snapshot.hash='different'
        $caught=$false
        try { $null=Invoke-WayrillLegacyPreparation $before 'owner' $handoff 0 }
        catch { $caught=$_.Exception.Message -like 'The applied configuration changed*' }
        Assert $caught 'A retry cannot authorize different profile bytes at the same revision'
    }
} finally {
    if (Test-Path -LiteralPath $handoff) { Remove-Item -LiteralPath $handoff }
    if (Test-Path -LiteralPath ($handoff+'.tmp')) { Remove-Item -LiteralPath ($handoff+'.tmp') }
}
@{passed=$true;checks=$script:checks}|ConvertTo-Json
