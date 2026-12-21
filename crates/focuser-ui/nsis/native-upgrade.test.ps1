$ErrorActionPreference = 'Stop'
# Exercise transaction decisions and file moves with isolated fixtures. COM,
# machine registration and the resident are represented by fixed test doubles.
foreach ($source in 'machine-startup.ps1', 'native-upgrade.ps1') {
    $tokens = $null
    $errors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseFile(
        (Join-Path $PSScriptRoot $source), [ref] $tokens, [ref] $errors)
    if ($errors.Count) { throw ($errors -join [Environment]::NewLine) }
    if ($source -eq 'native-upgrade.ps1') {
        $registryValues = $ast.Find({
            param($node)
            $node -is [System.Management.Automation.Language.AssignmentStatementAst] -and
                $node.Left.Extent.Text -ceq '$registeredValues'
        }, $false)
        . ([ScriptBlock]::Create($registryValues.Extent.Text))
    }
    foreach ($function in $ast.FindAll({
        param($node)
        $node -is [System.Management.Automation.Language.FunctionDefinitionAst]
    }, $false)) {
        . ([ScriptBlock]::Create($function.Extent.Text))
    }
}
. (Join-Path $PSScriptRoot 'build-identity.ps1')

function Assert-Rejected([scriptblock] $Operation, [string] $Reason) {
    try { & $Operation } catch {
        if ($_.Exception.Message -notlike "*$Reason*") { throw }
        return
    }
    throw "Expected rejection: $Reason"
}

$sid = 'S-1-5-21-100-200-300-1001'
$trusted = @($sid, 'S-1-5-18', 'S-1-5-32-544')
$uninstallName = 'Focuser'
$legacyUninstallName = 'Focuser Machine (Native Prototype)'
$taskName = 'Focuser'
$recoveryTaskName = 'Focuser Recovery'
$identityFile = 'build-identity.json'
$instanceFile = 'install-instance'
$setupOwners = @('S-1-5-18', 'S-1-5-32-544', 'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464')
$binaries = @('focuser-ui.exe', 'focuser-native.exe', 'focuser-cli.exe')
$payloadFiles = $binaries + @('uninstall.exe', $identityFile, $instanceFile)
$fixture = Join-Path ([IO.Path]::GetTempPath()) ('Focuser-stage1-' + [guid]::NewGuid().ToString('N'))
$directory = Join-Path $fixture 'installed'
$previous = Join-Path $fixture 'previous'
$journalFile = Join-Path $fixture 'transaction.json'
$installed = Join-Path $directory 'focuser-ui.exe'
$payload = Join-Path $fixture 'staged'
$chromeManifest = Join-Path $directory 'native-messaging/com.focuser.native.json'
$firefoxManifest = Join-Path $directory 'native-messaging/com.focuser.native.firefox.json'

function New-Entry([string] $Source, [string] $Owner = $sid) {
    $entry = [ordered]@{
        DisplayName = $uninstallName; InstallLocation = $directory
        UninstallString = '"' + $directory + '\uninstall.exe"'; NoModify = 1; NoRepair = 1
    }
    if ($Source) {
        $entry.DisplayVersion = '0.11.5'
        $entry.SourceSHA = $Source
        $entry.OwnerSid = $Owner
    }
    [pscustomobject] $entry
}

function New-Build([string] $Path, [string] $Source, [string] $Marker, [string] $Content) {
    $null = [IO.Directory]::CreateDirectory($Path)
    foreach ($name in $binaries + 'uninstall.exe') {
        [IO.File]::WriteAllText((Join-Path $Path $name), "$name $Content")
    }
    Write-NativeHostManifests $Path
    if ($Source) {
        $null = New-NativeBuildIdentity $Path '0.11.5' $Source (Join-Path $Path $identityFile)
        [IO.File]::WriteAllText((Join-Path $Path $instanceFile), $Marker)
    }
}

# Keep the real type and reparse checks. Fixture ownership and DACLs are not
# Program Files ACLs, so model the OS-read boundary for regular fixture files.
$checkRealAcl = (Get-Command Get-SafeItem -CommandType Function).ScriptBlock
function Get-SafeItem([string] $Path) {
    try { $item = Get-Item -LiteralPath $Path -Force }
    catch [System.Management.Automation.ItemNotFoundException] { return }
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Reparse point: $Path" }
    $item
}

$oldSource = 'a' * 40
$newSource = 'b' * 40
$oldMarker = '1' * 32
$newMarker = '2' * 32
try {
    $null = [IO.Directory]::CreateDirectory($fixture)
    New-Build $directory '' '' 'baseline'
    Assert-NativeEntry (New-Entry '') $null
    $legacyEntry = New-Entry ''
    $legacyEntry.DisplayName = $legacyUninstallName
    Assert-NativeEntry $legacyEntry $null
    $baselineFiles = Get-Inventory $directory -Baseline
    if ($baselineFiles.Count -ne 6) { throw 'Wrong baseline file inventory.' }
    $badEntry = New-Entry ''
    $badEntry.InstallLocation = Join-Path $fixture 'unknown'
    Assert-Rejected { Assert-NativeEntry $badEntry $null } 'does not identify'
    [IO.File]::WriteAllText((Join-Path $directory 'unknown.txt'), 'unknown')
    Assert-Rejected { Get-Inventory $directory -Baseline } 'Unknown native installation item'
    Remove-Item -LiteralPath (Join-Path $directory 'unknown.txt')
    if ($env:OS -eq 'Windows_NT') {
        $unsafeAcl = New-Item -ItemType Directory -Path (Join-Path $fixture 'writable')
        $acl = $unsafeAcl.GetAccessControl()
        $everyone = [Security.Principal.SecurityIdentifier]::new('S-1-1-0')
        $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($everyone, 'Modify', 'Allow'))
        $unsafeAcl.SetAccessControl($acl)
        Assert-Rejected { & $checkRealAcl $unsafeAcl.FullName } 'Unsafe'
        $unsafe = Join-Path $fixture 'junction'
        $null = New-Item -ItemType Junction -Path $unsafe -Target $directory
        Assert-Rejected { Get-ProtectedDirectory $unsafe } 'Reparse point'
        [IO.Directory]::Delete($unsafe)
    }
    Remove-SetupTree $directory

    New-Build $directory $oldSource $oldMarker 'old'
    New-Build $payload $newSource $newMarker 'new'
    $oldIdentity = Get-BuildIdentity (Join-Path $directory $identityFile)
    $newIdentity = Get-BuildIdentity (Join-Path $payload $identityFile)
    Assert-NativeEntry (New-Entry $oldSource) $oldIdentity
    $iconEntry = New-NativeEntry $oldIdentity
    if ($iconEntry.DisplayIcon -cne ('"' + $installed + '",0')) { throw 'Wrong Installed apps icon location.' }
    Assert-NativeEntry $iconEntry $oldIdentity
    $badIcon = New-NativeEntry $oldIdentity
    $badIcon.DisplayIcon = Join-Path $fixture 'unrelated.exe'
    Assert-Rejected { Assert-NativeEntry $badIcon $oldIdentity } 'does not identify the protected Focuser executable'
    if ($env:OS -eq 'Windows_NT') {
        $machineRegistry = [Microsoft.Win32.RegistryKey]::OpenBaseKey('CurrentUser', 'Registry64')
        $uninstallKey = 'Software\Focuser-entry-test-' + [guid]::NewGuid().ToString('N')
        try {
            Write-Entry (New-Entry $oldSource)
            Assert-Entry (New-Entry $oldSource)
            Write-Entry $iconEntry
            Assert-Entry $iconEntry
            Write-Entry (New-Entry $oldSource)
            Assert-Entry (New-Entry $oldSource)
            Write-Entry $iconEntry
            Write-Entry $null
            Assert-Entry $null
        } finally {
            $machineRegistry.DeleteSubKeyTree($uninstallKey, $false)
            $machineRegistry.Dispose()
        }
    }
    Assert-Rejected { Assert-NativeEntry (New-Entry $oldSource 'S-1-5-21-100-200-300-1002') $oldIdentity } 'account does not match'
    if ($oldIdentity.applicationVersion -cne $newIdentity.applicationVersion -or
        $oldIdentity.sourceSha -ceq $newIdentity.sourceSha) { throw 'Version and source SHA were conflated.' }
    $hostPath = Join-Path $payload 'focuser-native.exe'
    [IO.File]::AppendAllText($hostPath, 'tampered')
    Assert-Rejected { Get-BuildIdentity (Join-Path $payload $identityFile) } 'checksum mismatch'
    [IO.File]::WriteAllText($hostPath, 'focuser-native.exe new')

    $foreignTask = [pscustomobject] @{
        Definition = @{ Principal = @{ UserId = 'S-1-5-21-100-200-300-1002'; LogonType = 3; RunLevel = 1 } }
    }
    $foreignTask | Add-Member ScriptMethod GetSecurityDescriptor { param($flags) 'O:BA' }
    if ($env:OS -eq 'Windows_NT') {
        Assert-Rejected { Get-VerifiedTask $foreignTask } 'unexpected Focuser task'
    }

    $state = @{
        Trace = [Collections.Generic.List[string]]::new(); InFlight = $true
        Entry = $iconEntry; FailEntry = $false; FailRestore = $false
        ResidentStarted = $false; RefuseShutdown = $false; ShutdownRequests = 0
    }
    $saved = @(
        [pscustomobject] @{ Name = $recoveryTaskName; Enabled = $false; Definition = 'recovery' }
        [pscustomobject] @{ Name = $taskName; Enabled = $true; Definition = 'startup' }
    )
    $taskModel = @{
        $recoveryTaskName = [pscustomobject] @{ Enabled = $false; State = 1; Name = $recoveryTaskName }
        $taskName = [pscustomobject] @{ Enabled = $true; State = 3; Name = $taskName }
    }
    foreach ($task in $taskModel.Values) {
        $task | Add-Member ScriptMethod GetInstances {
            param($Flags)
            @{ Count = [int] ($this.Name -eq $recoveryTaskName -and $state.InFlight) }
        }
    }
    function Get-VerifiedTransactionTask($Task) { $taskModel[$Task.Name] }
    function Wait-Bounded($Seconds, $Ready, $Failure) {
        $state.Trace.Add($Failure)
        if (!(& $Ready)) { throw $Failure }
    }
    Assert-Rejected { Suspend-NativeTasks $saved } 'recovery task is still queued'
    if (!$taskModel[$taskName].Enabled) { throw 'Startup was touched before recovery drained.' }
    $state.InFlight = $false
    Suspend-NativeTasks $saved
    Assert-TasksQuiesced $saved
    Restore-TaskStates $saved
    if ($taskModel[$recoveryTaskName].Enabled -or !$taskModel[$taskName].Enabled) {
        throw 'Task preferences were not restored.'
    }

    function Read-Entry { $state.Entry }
    function Write-Entry($Values) {
        $state.Entry = $Values
        if ($state.FailEntry) {
            $state.FailEntry = $false
            throw 'Injected failure after writing the entry'
        }
    }
    function Assert-RegisteredHosts {}
    function Get-NativeProcesses {
        if ($state.HostBusy) {
            [pscustomobject] @{ Name = 'focuser-native.exe'; ProcessId = 456; ExecutablePath = $hostPath }
        }
    }
    function Invoke-SetupCheck($Action) {
        !($Action -ceq '--native-setup-upgrade-exit' -and $state.UpgradeExitMissing)
    }
    function Invoke-SetupProbe($Action, $Argument, $TimeoutMs, $Upgrade) {
        if ($Action -ceq '--native-setup-remove-hosts') { return @{ Success = $true } }
        if (!$taskModel[$taskName].Enabled -or $taskModel[$recoveryTaskName].Enabled) {
            throw 'Setup requested shutdown without the original task settings.'
        }
        if ($record.Schema -eq 2) {
            if ($Action -cne '--native-setup-upgrade-shutdown' -or $Argument -cne "123 $newMarker" -or
                $Upgrade.PriorInstance -cne $oldMarker -or $Upgrade.NextEntry.SourceSHA -cne $newSource) {
                throw 'Setup did not bind authorization to the upgrade transaction.'
            }
        } elseif ($Action -cne '--native-setup-shutdown' -or $Argument -ne 123 -or $Upgrade) {
            throw 'A repair or uninstall requested protected upgrade authorization.'
        }
        $state.ShutdownRequests++
        if ($state.IdentityFailure) { return @{ Success = $false; Reason = $state.IdentityFailure } }
        if ($state.RefuseShutdown) {
            return @{ Success = $false; Reason = 'Deep Work is locked. Wait for protection to end.' }
        }
        return @{ Success = $true; Reason = '' }
    }
    function Restore-Resident([bool] $ShouldRun, [string] $UpgradeId, $Trial) {
        if ($state.FailRestore -and $Trial) { throw 'Injected finalization failure' }
        $state.ResidentStarted = $ShouldRun
    }

    $record = [pscustomobject] @{
        Schema = 2; Sid = $sid; Id = $newMarker; Operation = 'Install'
        Clean = $false; Baseline = $false; WasRunning = $true; ResidentPid = 123
        Tasks = $saved; PriorEntry = $iconEntry; NextEntry = New-NativeEntry $newIdentity
        Prior = [pscustomobject] (Get-Inventory $directory)
        Next = [pscustomobject] (Get-Inventory $payload)
        PriorInstance = $oldMarker; InstallCommitted = $false; UninstallCommitted = $false
    }

    Save-SetupJournal $record
    [IO.File]::AppendAllText($hostPath, 'tampered')
    Assert-Rejected { Invoke-NativeReplacement $record $payload } 'Verification failed'
    if ($state.ShutdownRequests -ne 0) { throw 'Setup requested shutdown for a changed payload.' }
    [IO.File]::WriteAllText($hostPath, 'focuser-native.exe new')

    $state.HostBusy = $true
    Assert-Rejected { Invoke-NativeReplacement $record $payload } 'still using the installation'
    if ($state.ShutdownRequests) { throw 'Setup requested shutdown with a live native host.' }
    $state.HostBusy = $false
    $state.IdentityFailure = 'PowerShell coordinator image mismatch'
    Assert-Rejected { Invoke-NativeReplacement $record $payload } $state.IdentityFailure
    if ($state.ShutdownRequests -ne 1 -or !$taskModel[$taskName].Enabled -or
        $taskModel[$recoveryTaskName].Enabled -or (Test-Path -LiteralPath $previous)) {
        throw 'Identity failure retried shutdown, suspended tasks or moved the prior build.'
    }
    if ((Repair-PendingSetup) -cne 'RolledBack') { throw 'Identity failure did not roll back.' }
    Assert-Inventory $directory $record.Prior
    Assert-Entry $record.PriorEntry
    if (!$state.ResidentStarted -or (Test-Path -LiteralPath $journalFile)) {
        throw 'Identity refusal did not restore the original running state.'
    }
    $state.IdentityFailure = $null
    Save-SetupJournal $record
    $state.RefuseShutdown = $true
    Assert-Rejected { Invoke-NativeReplacement $record $payload } 'Deep Work is locked'
    if (!$taskModel[$taskName].Enabled -or $taskModel[$recoveryTaskName].Enabled -or (Test-Path -LiteralPath $previous)) {
        throw 'A protection refusal changed the scheduled tasks or moved the installed build.'
    }
    $null = Repair-PendingSetup
    $state.RefuseShutdown = $false
    $state.ResidentStarted = $false
    Save-SetupJournal $record
    $state.FailEntry = $true
    Assert-Rejected { Invoke-NativeReplacement $record $payload } 'Injected failure'
    if ($state.ResidentStarted -or (Test-Path -LiteralPath $directory)) { throw 'The replacement crossed commit before rollback.' }
    $null = Repair-PendingSetup
    Assert-Inventory $directory $record.Prior
    Assert-Entry $record.PriorEntry
    if ($state.ShutdownRequests -ne 3 -or !$state.ResidentStarted -or (Test-Path -LiteralPath $journalFile) -or (Test-Path -LiteralPath $previous) -or
        !$taskModel[$taskName].Enabled -or $taskModel[$recoveryTaskName].Enabled) {
        throw 'Rollback did not restore the prior running and task state.'
    }

    $legacy = $record.psobject.Copy()
    $legacy.Schema = 1
    $legacy.Baseline = $true
    Assert-Rejected { Stop-NativeForReplacement $legacy $payload } 'use Quit from the tray'
    if ($state.ShutdownRequests -ne 3) { throw 'A baseline upgrade requested automatic shutdown.' }

    foreach ($reason in 'Use Quit from the tray, then rerun setup.', 'Installed Focuser does not support automatic upgrade shutdown.') {
        Save-SetupJournal $record
        $state.IdentityFailure = $reason
        $waits = $state.Trace.Count
        $requests = $state.ShutdownRequests
        Assert-Rejected { Invoke-NativeReplacement $record $payload } $reason
        if ($state.ShutdownRequests -ne ($requests + 1) -or $state.Trace.Count -ne $waits -or
            !$taskModel[$taskName].Enabled -or $taskModel[$recoveryTaskName].Enabled -or (Test-Path -LiteralPath $previous)) {
            throw 'An incompatible resident entered the shutdown wait or changed the installation.'
        }
        $state.IdentityFailure = $null
        $null = Repair-PendingSetup
    }

    Save-SetupJournal $record
    $state.UpgradeExitMissing = $true
    Assert-Rejected { Invoke-NativeReplacement $record $payload } 'did not record an authorized exit'
    if (!$taskModel[$taskName].Enabled -or $taskModel[$recoveryTaskName].Enabled -or (Test-Path -LiteralPath $previous)) {
        throw 'Setup retired the prior build or suspended its tasks without the upgrade marker.'
    }
    $state.UpgradeExitMissing = $false
    $null = Repair-PendingSetup

    $state.ResidentStarted = $false
    Save-SetupJournal $record
    $details = Invoke-NativeReplacement $record $payload
    if ($details -match 'close.*browser') { throw 'Setup asked to close a browser without a native host.' }
    $state.FailRestore = $true
    if ((Complete-PublishedUpgrade $record) -cne 'Injected finalization failure') {
        throw 'Expected readiness failure and automatic rollback after publication.'
    }
    Assert-Inventory $directory $record.Prior
    Assert-Entry $record.PriorEntry
    if (!$state.ResidentStarted -or (Test-Path -LiteralPath $journalFile) -or
        (Test-Path -LiteralPath "$previous.rejected")) { throw 'Failed readiness did not restore enforcement.' }

    $state.FailRestore = $false
    $state.ResidentStarted = $false
    # A new attempt after an explicit tray Quit needs no shutdown exchange.
    $record.WasRunning = $false
    $requests = $state.ShutdownRequests
    New-Build $payload $newSource $newMarker 'new'
    Save-SetupJournal $record
    Invoke-NativeReplacement $record $payload
    if ((Get-SetupDisposition $record) -cne 'Published') { throw 'Upgrade committed before readiness verification.' }
    if ((Repair-PendingSetup) -cne 'Committed') { throw 'The verified replacement failed to commit.' }
    Assert-Entry $record.NextEntry
    Assert-Inventory $directory $record.Next
    if ($state.ShutdownRequests -ne $requests -or !$state.ResidentStarted -or
        !$taskModel[$taskName].Enabled -or $taskModel[$recoveryTaskName].Enabled) {
        throw 'The replacement did not restore the prior running and task preferences.'
    }

    # A repair of the same build is still a separate transaction. The
    # existing installed marker must never be mistaken for this repair.
    $record.Schema = 1
    $record.WasRunning = $true
    $record.Id = '3' * 32
    $record.Prior = $record.Next
    $record.PriorEntry = $record.NextEntry
    New-Build $payload $newSource $record.Id 'new'
    $record.Next = [pscustomobject] (Get-Inventory $payload)
    Save-SetupJournal $record
    if ((Get-SetupDisposition $record) -cne 'Rollback') { throw 'Unpublished same-SHA repair was treated as committed.' }
    Invoke-NativeReplacement $record $payload
    if ((Get-SetupDisposition $record) -cne 'Committed') { throw 'Published same-SHA repair was treated as uncommitted.' }
    $null = Repair-PendingSetup
    Assert-Inventory $directory $record.Next
    Assert-Entry $record.NextEntry

    # Uninstall rewrites an existing journal after retiring the live directory.
    # Exercise the real three-argument File.Replace under Windows PowerShell.
    function Remove-CleanTasks {}
    function Set-MachineHostRegistrations($Mode) {
        if ($Mode -cne 'Remove') { throw 'Unexpected browser integration change.' }
    }
    function Assert-NoMachineHosts {}
    $record.Operation = 'Uninstall'
    $record.Prior = $record.Next
    $record.PriorEntry = $record.NextEntry
    Save-SetupJournal $record
    Invoke-NativeReplacement $record $payload
    $persisted = [IO.File]::ReadAllText($journalFile) | ConvertFrom-Json
    if (!$persisted.UninstallCommitted -or (Test-Path -LiteralPath "$journalFile.new")) {
        throw 'The uninstall commit was not persisted through atomic replacement.'
    }
    if ((Repair-PendingSetup) -cne 'Committed') { throw 'Uninstall recovered as a rollback.' }
    Assert-Entry $null
    if ((Test-Path -LiteralPath $directory) -or (Test-Path -LiteralPath $previous) -or (Test-Path -LiteralPath $journalFile)) {
        throw 'Committed uninstall left transaction files behind.'
    }
    Write-Output 'Native NSIS recognition, build identity, task races, rollback, and uninstall commit checks passed.'
} finally {
    if ([IO.Directory]::Exists($fixture)) { [IO.Directory]::Delete($fixture, $true) }
}
