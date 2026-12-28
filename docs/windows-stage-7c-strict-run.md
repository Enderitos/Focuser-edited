# Stage 7C strict runtime on interactive Windows x64

Use the [original attested ZIP](https://github.com/Enderitos/Focuser-edited/actions/runs/52227553052/artifacts/18022468619) on an isolated Windows x64 test system on AC. Stay signed in as the same administrator account with a normal unelevated Explorer desktop. Keep Defender real-time protection enabled. Leave installed Focuser files and tasks alone. Use Git, current GitHub CLI, and 64-bit Windows PowerShell 5.1. Stop on a detection, failed check, or execution policy block.

## 1. Verify in ordinary PowerShell

Paste the block into the interactive shell. The signer digest and ref identify the workflow run. The manifest inside the attested ZIP binds it to the separately checked-out application source.

```powershell
$ErrorActionPreference = 'Stop'
$repo = 'Enderitos/Focuser-edited'
$ref = 'refs/heads/codex/slint-stage-7c-strict-runtime'
$source = 'bab536ea874cea632512fa9a38f31ead39f528a7'
$workflow = '4ddc03ccfd1d3e4ff8d01cbf9a1da08da3aff876'
$run = '52227553052'
$attempt = '1'
$artifact = '18022468619'
$zipSha = 'c68efd224616c9b7532434b8883a52f0f3fc004b6fbaedf840c4a0b0c76c673e'
$exePin = 'a6e453c93cba34aede6dfce08e8902a57a28b728394f1fd0786458cafd52936a'
$wrapperRevision = '3312f856cd2ae425253cfdb54f9d6a2d898bdfe5'
$wrapperSha = '0171bb3ff51ec99a1cf7f7bd0ad8b1f31aac62ede73d40923caa92c79769aa89'
$zip = (Get-Item -LiteralPath (Read-Host 'Full path to the original artifact ZIP')).FullName
if ((Get-FileHash -Algorithm SHA256 -LiteralPath $zip).Hash -ine $zipSha) {
    throw 'ZIP digest mismatch.'
}
$proof = gh attestation verify $zip --repo $repo `
    --signer-workflow "$repo/.github/workflows/windows-slint-strict-runtime.yml" `
    --signer-digest $workflow --source-digest $workflow --source-ref $ref `
    --deny-self-hosted-runners --predicate-type 'https://slsa.dev/provenance/v1' --format json
if ($LASTEXITCODE -ne 0) { throw 'Attestation verification failed.' }
$invocation = "https://github.com/$repo/actions/runs/$run/attempts/$attempt"
$subject = "focuser-slint-strict-$run-$attempt-$artifact.zip"
$results = ConvertFrom-Json -InputObject ($proof -join [Environment]::NewLine)
$verified = @($results | Where-Object {
    $_.verificationResult.signature.certificate.runInvocationURI -ceq $invocation -and
    @($_.verificationResult.statement.subject | Where-Object {
        $_.name -ceq $subject -and $_.digest.sha256 -ieq $zipSha
    }).Count -eq 1
})
if (!$verified.Count) { throw 'Verified attestation does not identify this run, attempt and artifact.' }

Add-Type -AssemblyName System.IO.Compression.FileSystem
$archive = [IO.Compression.ZipFile]::OpenRead($zip)
try {
    $entries = @($archive.Entries | ForEach-Object { $_.FullName } | Sort-Object)
    if (($entries -join ',') -cne 'focuser-slint-test.exe,manifest.json') {
        throw 'Unexpected artifact contents.'
    }
} finally {
    $archive.Dispose()
}
$scratch = Join-Path $env:LOCALAPPDATA ('FocuserSlintVerify-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $scratch | Out-Null
$payload = Join-Path $scratch 'payload'
Expand-Archive -LiteralPath $zip -DestinationPath $payload
$manifest = Get-Content -Raw -LiteralPath (Join-Path $payload 'manifest.json') | ConvertFrom-Json
$build = 'test --locked --release --target x86_64-pc-windows-msvc -p focuser-ui --no-default-features --features native-slint --bin focuser-ui --no-run --message-format=json'
if ($manifest.repository -cne $repo -or $manifest.source_sha -cne $source -or
    $manifest.workflow_sha -cne $workflow -or
    $manifest.workflow_ref -cne "$repo/.github/workflows/windows-slint-strict-runtime.yml@$ref" -or $manifest.run_id -cne $run -or
    $manifest.run_attempt -cne $attempt -or $manifest.target -cne 'x86_64-pc-windows-msvc' -or
    $manifest.rustc -cnotcontains 'release: 1.100.1' -or
    $manifest.rustc -cnotcontains 'host: x86_64-pc-windows-msvc' -or
    ($manifest.cargo_args -join ' ') -cne $build -or $manifest.executable.name -cne 'focuser-slint-test.exe') {
    throw 'Unexpected build manifest.'
}
$exe = Join-Path $payload 'focuser-slint-test.exe'
$exeSha = (Get-FileHash -Algorithm SHA256 -LiteralPath $exe).Hash
if ($exeSha -ine $manifest.executable.sha256 -or $exeSha -ine $exePin) { throw 'Executable digest mismatch.' }

# Verify the lockfile at the attested workflow revision.
$checkout = Join-Path $scratch 'workflow'
git clone -q --no-checkout --single-branch --branch codex/slint-stage-7c-strict-runtime "https://github.com/$repo.git" $checkout
if ($LASTEXITCODE -ne 0) { throw 'Git clone failed.' }
git -C $checkout -c core.autocrlf=false checkout -q --detach $workflow
if ($LASTEXITCODE -ne 0) { throw 'Workflow checkout failed.' }
git -C $checkout diff --quiet $source $workflow -- Cargo.lock
if ($LASTEXITCODE -ne 0) { throw 'Cargo.lock differs from the pinned source.' }
$lockPath = Join-Path $checkout 'Cargo.lock'
$lockHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $lockPath).Hash
# Windows runners can materialize the same Git blob with CRLF line endings.
$lockText = [IO.File]::ReadAllText($lockPath).Replace("`r`n", "`n").Replace("`n", "`r`n")
$hasher = [Security.Cryptography.SHA256]::Create()
try {
    $crlfHash = [BitConverter]::ToString($hasher.ComputeHash([Text.Encoding]::UTF8.GetBytes($lockText))).Replace('-', '')
} finally {
    $hasher.Dispose()
}
if ($manifest.cargo_lock_sha256 -ine $lockHash -and $manifest.cargo_lock_sha256 -ine $crlfHash) {
    throw 'Cargo.lock digest mismatch.'
}
# Retrieve the separately pinned Stage 6D reference wrapper without CRLF conversion.
git -C $checkout fetch -q origin refs/heads/codex/slint-stage-6d-strict-runtime
if ($LASTEXITCODE -ne 0) { throw 'Reference wrapper fetch failed.' }
git -C $checkout -c core.autocrlf=false checkout -q --detach $wrapperRevision
if ($LASTEXITCODE -ne 0) { throw 'Reference wrapper checkout failed.' }
$wrapper = Join-Path $checkout 'crates\focuser-ui\nsis\slint-scheduled.test.ps1'
if ((Get-FileHash -Algorithm SHA256 -LiteralPath $wrapper).Hash -ine $wrapperSha) {
    throw 'Wrapper digest mismatch.'
}
$manifest.pe_dependencies
[pscustomobject]@{ Exe = $exe; ExeSha = $exeSha; Wrapper = $wrapper; WrapperSha = $wrapperSha; Scratch = $scratch }
```

If an imported MSVC runtime DLL is missing, obtain Microsoft's official x64 Visual C++ Redistributable.

## 2. Validate in elevated PowerShell

If block 1 already passed for this ZIP and its verified files are still available, reuse its printed executable path.

The previous error grouped owner, group and DACL protection into one message, so it cannot identify the differing field. The readback below logs each field and ACE. Task Scheduler can normalize descriptors and adds a principal ACE by default. Registration uses `TASK_CREATE | TASK_DONT_ADD_PRINCIPAL_ACE` with the task disabled. If necessary, the block reapplies the explicit descriptor once while disabled and verifies it again before enabling. ACE order, primary group metadata and equivalent grant masks may differ. An unprivileged owner, an unprotected DACL, or any grant outside SYSTEM and Administrators still stops the run. [Task Scheduler registration flags](https://learn.microsoft.com/en-us/windows/win32/api/taskschd/ne-taskschd-task_creation)

Review the following interactive commands before pasting them as one block into 64-bit Windows PowerShell running as administrator in the same desktop account. They inline the Stage 6D strict wrapper checks, add ACL readback and Defender detection comparison, and do not load or execute a PowerShell script file. Interactive commands are not authenticated by an Authenticode signature. Compare them with the pinned reference wrapper from block 1 before use. Your existing Windows and PowerShell policies still apply. Stop if a policy prevents execution.

```powershell
$ErrorActionPreference = 'Stop'
$ExecutablePath = Read-Host 'Verified Exe path from block 1'
$ExpectedSha256 = 'a6e453c93cba34aede6dfce08e8902a57a28b728394f1fd0786458cafd52936a'
$ReportHostedShellLimitation = $false
function Get-ScheduledSlintOutcome($Completed, $ExitCode, $TestLog, $OwnerLog) {
    $testName = 'platform::slint_process::tests::scheduled_owner_opens_unelevated_slint_window'
    if ($Completed -and $ExitCode -eq 0 -and ($TestLog -ccontains "ok $testName")) {
        return 'Passed'
    }
    # Only the verified shell-token rejection qualifies. Other launch errors,
    # missing evidence, and timeouts remain test failures.
    if ($Completed -and $ExitCode -eq 101 -and ($TestLog -ccontains "failed $testName") -and
        ($OwnerLog -cmatch '^\s+The interactive shell is elevated\s*$')) {
        return 'BlockedElevatedShell'
    }
    return 'Failed'
}

$ErrorActionPreference = 'Stop'
if ([bool] $ExecutablePath -ne [bool] $ExpectedSha256) {
    throw 'Supply both the verified executable path and its expected SHA-256.'
}
if ($ExecutablePath -and $ReportHostedShellLimitation) {
    throw 'Prebuilt validation requires strict runtime mode.'
}

function Confirm-DefenderEnabled {
    $status = Get-MpComputerStatus
    if (!$status.AMServiceEnabled -or !$status.AntivirusEnabled -or !$status.RealTimeProtectionEnabled) {
        throw 'Microsoft Defender and real-time protection must be enabled.'
    }
}

function Confirm-AcPower {
    Add-Type -AssemblyName System.Windows.Forms
    if ([System.Windows.Forms.SystemInformation]::PowerStatus.PowerLineStatus -ne [System.Windows.Forms.PowerLineStatus]::Online) {
        throw 'AC power is not confirmed. Stop before registering or starting the task.'
    }
    Write-Output 'AC power confirmed.'
}

function Confirm-StrictTaskSecurity($Task, [string] $Requested) {
    $readBack = $Task.GetSecurityDescriptor(7) # OWNER | GROUP | DACL
    Write-Output "Requested task SDDL: $Requested"
    Write-Output "Actual task SDDL:    $readBack"

    $expected = [Security.AccessControl.RawSecurityDescriptor]::new($Requested)
    $actual = [Security.AccessControl.RawSecurityDescriptor]::new($readBack)
    $protectedFlag = [Security.AccessControl.ControlFlags]::DiscretionaryAclProtected
    $presentFlag = [Security.AccessControl.ControlFlags]::DiscretionaryAclPresent
    $protected = ($actual.ControlFlags -band $protectedFlag) -ne 0
    Write-Output "Owner SID: requested=$($expected.Owner.Value), actual=$($actual.Owner.Value)"
    Write-Output "Group SID: requested=$($expected.Group.Value), actual=$($actual.Group.Value)"
    Write-Output "DACL protected: requested=$([bool]($expected.ControlFlags -band $protectedFlag)), actual=$protected"
    Write-Output "Descriptor flags: requested=$($expected.ControlFlags), actual=$($actual.ControlFlags)"
    foreach ($entry in @(@{ Label = 'Requested'; Descriptor = $expected }, @{ Label = 'Actual'; Descriptor = $actual })) {
        $index = 0
        foreach ($ace in $entry.Descriptor.DiscretionaryAcl) {
            if ($ace -is [Security.AccessControl.KnownAce]) {
                Write-Output ('{0} ACE[{1}]: SID={2} type={3} flags={4} mask=0x{5:X8}' -f
                    $entry.Label, $index, $ace.SecurityIdentifier.Value, $ace.AceType, $ace.AceFlags, $ace.AccessMask)
            } else {
                Write-Output "$($entry.Label) ACE[${index}]: unrecognized type $($ace.AceType), flags $($ace.AceFlags)"
            }
            $index++
        }
    }

    # Primary-group metadata does not grant access. Require a privileged owner
    # and an explicit, protected DACL before interpreting any effective grants.
    if ($actual.Owner.Value -notin @('S-1-5-32-544', 'S-1-5-18') -or !$protected -or
        ($actual.ControlFlags -band $presentFlag) -eq 0 -or $null -eq $actual.DiscretionaryAcl) {
        throw 'Task security requires a privileged owner and a present, protected DACL.'
    }

    # With only explicit, unconditional allow ACEs, the effective grant for
    # each SID is the union of its masks, independent of order or ACE splitting.
    # This is a proof for the restricted ACL shape below, not a token probe.
    $full = 0x001F01FF # FILE_ALL_ACCESS (SDDL FA)
    $grants = @{ 'S-1-5-18' = 0; 'S-1-5-32-544' = 0 }
    foreach ($ace in $actual.DiscretionaryAcl) {
        if ($ace -isnot [Security.AccessControl.CommonAce] -or $ace.IsCallback -or
            $ace.AceType -ne 'AccessAllowed' -or $ace.AceFlags -ne 'None') {
            throw 'Unexpected task ACE type or flags. Effective access cannot be established.'
        }
        $trustee = $ace.SecurityIdentifier.Value
        if (!$grants.ContainsKey($trustee)) {
            throw "Unexpected task grant to $trustee. The task may have received an automatic principal ACE."
        }
        $mask = $ace.AccessMask
        if ($mask -band 0x10000000) { # GENERIC_ALL maps to FILE_ALL_ACCESS
            $mask = ($mask -bxor 0x10000000) -bor $full
        }
        if (($mask -band (-bnot $full)) -ne 0) { throw "Unexpected task access mask for $trustee." }
        $grants[$trustee] = $grants[$trustee] -bor $mask
    }
    foreach ($trustee in $grants.Keys) {
        Write-Output ('Effective task DACL grant for {0}: 0x{1:X8}' -f $trustee, $grants[$trustee])
        if ($grants[$trustee] -ne $full) { throw "Missing full task access for $trustee." }
    }
    Write-Output 'Task access is restricted to SYSTEM and enabled Administrators.'
}

function Invoke-ScheduledSlintTest([string] $Executable, [string] $Temp) {
    $scheduler = New-Object -ComObject 'Schedule.Service'
    $scheduler.Connect()
    $root = $scheduler.GetFolder('\')
    $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $name = 'Focuser-SlintTest-' + [guid]::NewGuid().ToString('N')
    $logDirectory = if ($ExecutablePath) { Split-Path -Parent $Temp } else { $Temp }
    $log = Join-Path $logDirectory "$name.log"
    $trace = Join-Path $temp "$name.trace"
    $definition = $scheduler.NewTask(0)
    $definition.Principal.UserId = $sid
    $definition.Principal.LogonType = 3 # Interactive token, as in the installed startup task.
    $definition.Principal.RunLevel = 1 # Highest available.
    $definition.Settings.ExecutionTimeLimit = 'PT1M'
    $definition.Settings.Enabled = $false
    $action = $definition.Actions.Create(0)
    $action.Path = $Executable
    $action.WorkingDirectory = Split-Path -Parent $action.Path
    $action.Arguments = '--ignored --exact platform::slint_process::tests::scheduled_owner_opens_unelevated_slint_window --logfile "{0}" --skip "{1}"' -f $log, $trace

    Confirm-AcPower
    # SYSTEM and Administrators receive full access. The unelevated desktop
    # user receives no task mutation, launch, or permission-change rights.
    $taskSddl = 'O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)'
    $task = $root.RegisterTaskDefinition($name, $definition, 18, $sid, $null, 3, $taskSddl)
    if ($ExecutablePath) { Write-Output "Strict Slint task: $name" }
    try {
        if ($task.Enabled) { throw 'Task registration did not preserve the disabled state.' }
        try {
            Confirm-StrictTaskSecurity $task $taskSddl
        } catch {
            Write-Output "Registration security check failed: $($_.Exception.Message)"
            # Reapply once while disabled, as in the production scheduler setup.
            $task.SetSecurityDescriptor($taskSddl, 16) # TASK_DONT_ADD_PRINCIPAL_ACE
            $task = $root.GetTask($name)
            if ($task.Enabled) { throw 'The temporary task must remain disabled during ACL verification.' }
            Confirm-StrictTaskSecurity $task $taskSddl
        }
        if ($ExecutablePath) {
            $registered = $root.GetTask($name).Definition
            $account = [string] $registered.Principal.UserId
            $registeredSid = if ($account -match '^S-1-') { $account } else {
                [Security.Principal.NTAccount]::new($account).Translate(
                    [Security.Principal.SecurityIdentifier]).Value
            }
            if ($registeredSid -cne $sid -or $registered.Principal.LogonType -ne 3 -or
                $registered.Principal.RunLevel -ne 1 -or $registered.Triggers.Count -ne 0 -or
                $registered.Settings.Enabled -or !$registered.Settings.AllowDemandStart -or
                $registered.Settings.ExecutionTimeLimit -cne 'PT1M' -or
                $registered.Actions.Count -ne 1 -or $registered.Actions.Item(1).Path -ine $Executable -or
                $registered.Actions.Item(1).WorkingDirectory -ine $action.WorkingDirectory -or
                $registered.Actions.Item(1).Arguments -cne $action.Arguments) {
                throw 'The registered strict test task differs from the expected interactive definition.'
            }
            $session = [Diagnostics.Process]::GetCurrentProcess().SessionId
            Write-Output "Verified interactive highest-privilege task. Account $account SID $sid launcher session $session."
            Write-Output ('Task conditions: demand start, one-minute limit, battery launch blocked={0}, stop on battery={1}' -f
                $registered.Settings.DisallowStartIfOnBatteries, $registered.Settings.StopIfGoingOnBatteries)
        }
        Confirm-AcPower
        $task.Enabled = $true
        $task = $root.GetTask($name)
        if (!$task.Enabled) { throw 'The verified temporary task did not become enabled.' }
        Confirm-StrictTaskSecurity $task $taskSddl
        Confirm-AcPower
        $previousRun = $task.LastRunTime
        $requestedAt = Get-Date
        $null = $task.Run($null)
        $deadline = $requestedAt.AddSeconds(60)
        $completed = $false
        do {
            $task = $root.GetTask($name)
            $lastRun = $task.LastRunTime
            if ($task.State -eq 3 -and $task.GetInstances(0).Count -eq 0 -and
                $task.LastTaskResult -ne 0x41303 -and $lastRun -gt $previousRun -and
                $lastRun -ge $requestedAt.AddSeconds(-2) -and $lastRun -le (Get-Date).AddSeconds(2)) {
                Write-Output "Verified fresh task start: $lastRun (requested $requestedAt; previous $previousRun)."
                $completed = $true
                break
            }
            Start-Sleep -Milliseconds 500
        } while ((Get-Date) -lt $deadline)
        $testLog = @(if (Test-Path -LiteralPath $log) { Get-Content -LiteralPath $log })
        $testLog
        $ownerLog = @()
        foreach ($role in 'owner', 'child') {
            $diagnostic = [IO.Path]::ChangeExtension($trace, "$role.log")
            if (Test-Path -LiteralPath $diagnostic -PathType Leaf) {
                if ($ExecutablePath -and ((Get-Item -LiteralPath $diagnostic -Force).Attributes -band
                    [IO.FileAttributes]::ReparsePoint)) {
                    throw 'Unexpected link in the scheduled test diagnostics.'
                }
                Write-Output "Scheduled Slint $role diagnostics"
                $lines = @(Get-Content -LiteralPath $diagnostic)
                $lines
                if ($role -ceq 'owner') { $ownerLog = $lines }
            }
        }
        $outcome = Get-ScheduledSlintOutcome $completed $task.LastTaskResult $testLog $ownerLog
        if ($outcome -ceq 'Passed') {
            if ($ExecutablePath) { Write-Output 'Task completed with result 0x00000000 and zero running instances.' }
            Write-Output 'Scheduled Slint runtime validation passed.'
        } elseif ($outcome -ceq 'BlockedElevatedShell') {
            $message = 'Scheduled Slint runtime validation BLOCKED. The interactive shell is elevated. A passing strict run on interactive Windows is required.'
            if (!$ReportHostedShellLimitation) { throw $message }
            Write-Output "::warning::$message"
            if ($env:GITHUB_STEP_SUMMARY) { $message >> $env:GITHUB_STEP_SUMMARY }
        } else {
            throw ('Scheduled Slint launch test failed (task result 0x{0:X8}).' -f [int] $task.LastTaskResult)
        }
    } finally {
        try { $task.Stop(0) } finally { $root.DeleteTask($name, 0) }
        if ($ExecutablePath) {
            if (@($root.GetTasks(1) | Where-Object { $_.Name -ceq $name }).Count) {
                throw 'The temporary strict Slint task still exists.'
            }
            Write-Output "Temporary task removed: $name"
        }
    }
}

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
if ($env:PROCESSOR_ARCHITECTURE -cne 'AMD64' -or
    !$principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator) -or
    [Diagnostics.Process]::GetCurrentProcess().SessionId -eq 0) {
    throw 'Use elevated 64-bit Windows PowerShell in the signed-in desktop user session.'
}
Confirm-DefenderEnabled
$admins = [Security.Principal.SecurityIdentifier]::new('S-1-5-32-544')
$system = [Security.Principal.SecurityIdentifier]::new('S-1-5-18')
$programFiles = [Environment]::GetFolderPath([Environment+SpecialFolder]::ProgramFiles)
$stage = Join-Path $programFiles ('Focuser-SlintTest-' + [guid]::NewGuid().ToString('N'))
$acl = [Security.AccessControl.DirectorySecurity]::new()
$acl.SetOwner($admins)
$acl.SetAccessRuleProtection($true, $false)
foreach ($sid in $admins, $system, $identity.User) {
    $rights = if ($sid -eq $identity.User) { 'ReadAndExecute' } else { 'FullControl' }
    $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
        $sid, $rights, 'ContainerInherit,ObjectInherit', 'None', 'Allow'))
}

# Suppress an implicit WRITE_DAC grant if a new file's default owner is the
# desktop user's SID. Administrators still have explicit full control.
$ownerRights = [Security.Principal.SecurityIdentifier]::new('S-1-3-4')
$acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
    $ownerRights, 'ReadPermissions', 'ContainerInherit,ObjectInherit', 'None', 'Allow'))

# Windows PowerShell 5.1 creates the directory with this ACL in one operation.
# The split-token desktop user can read and execute the staged image, but
# cannot replace it, add adjacent DLLs, or rewrite the directory permissions.
if (Test-Path -LiteralPath $stage) { throw 'The private staging directory already exists.' }
$null = [IO.Directory]::CreateDirectory($stage, $acl)
try {
    Write-Output "Strict Slint staging directory: $stage"
    $actual = Get-Acl -LiteralPath $stage
    if (!$actual.AreAccessRulesProtected -or $actual.Owner -ne $admins.Translate([Security.Principal.NTAccount]).Value) { throw 'Staging ACL owner or inheritance differs.' }
    $actualRules = @($actual.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]))
    $expectedRules = @($acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]))
    $fingerprint = { param($r) "$(($r.IdentityReference).Value)|$($r.FileSystemRights)|$($r.AccessControlType)|$($r.InheritanceFlags)|$($r.PropagationFlags)|$($r.IsInherited)" }
    $actualSet = @($actualRules | ForEach-Object { & $fingerprint $_ } | Sort-Object)
    $expectedSet = @($expectedRules | ForEach-Object { & $fingerprint $_ } | Sort-Object)
    if (Compare-Object $actualSet $expectedSet) { throw 'Staging ACL differs from the requested protected ACL.' }

    $evidence = Join-Path $stage 'runtime-transcript.log'
    Start-Transcript -LiteralPath $evidence -NoClobber
    Write-Output 'Candidate source: bab536ea874cea632512fa9a38f31ead39f528a7'
    Write-Output 'Workflow revision: 4ddc03ccfd1d3e4ff8d01cbf9a1da08da3aff876'
    Write-Output 'Run ID: 52227553052; attempt: 1; artifact ID: 18022468619'
    Write-Output "Expected executable SHA-256: $ExpectedSha256"
    $before = @((Get-MpThreatDetection) | ForEach-Object { "$($_.DetectionID)|$($_.LastThreatStatusChangeTime)" })
    $exe = Join-Path $stage 'focuser-slint-test.exe'
    $inputPath = (Get-Item -LiteralPath $ExecutablePath).FullName
    [IO.File]::Copy($inputPath, $exe)
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $exe).Hash -ine $ExpectedSha256) {
        throw 'The staged executable does not match the verified SHA-256.'
    }
    Write-Output "Verified executable SHA-256: $ExpectedSha256"

    # The unelevated fixture creates its own diagnostic file. Allow file
    # creation only in this separate directory; the executable stays read-only.
    $diagnostics = Join-Path $stage 'diagnostics'
    $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
        $identity.User, 'CreateFiles', 'None', 'None', 'Allow'))
    $creator = [Security.Principal.SecurityIdentifier]::new('S-1-3-0')
    $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
        $creator, 'Write', 'ObjectInherit', 'InheritOnly', 'Allow'))
    $null = [IO.Directory]::CreateDirectory($diagnostics, $acl)
    $diagAcl = Get-Acl -LiteralPath $diagnostics
    $actualSet = @($diagAcl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]) | ForEach-Object { & $fingerprint $_ } | Sort-Object)
    $expectedSet = @($acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]) | ForEach-Object { & $fingerprint $_ } | Sort-Object)
    if (!$diagAcl.AreAccessRulesProtected -or $diagAcl.Owner -ne $admins.Translate([Security.Principal.NTAccount]).Value -or (Compare-Object $actualSet $expectedSet)) { throw 'Diagnostics ACL differs from the requested protected ACL.' }

    try {
        Invoke-ScheduledSlintTest $exe $diagnostics
    } finally {
        Confirm-DefenderEnabled
        Write-Output 'Defender service, antivirus and real-time protection confirmed.'
        $new = @((Get-MpThreatDetection) | Where-Object { "$($_.DetectionID)|$($_.LastThreatStatusChangeTime)" -cnotin $before })
        if ($new.Count) { throw 'Defender recorded a new or updated detection.' }
        Write-Output 'Defender reports no new or updated detections.'
    }
} finally {
    try {
        if ($evidence -and (Test-Path -LiteralPath $evidence)) {
            Stop-Transcript
            Write-Host 'Copy the following transcript before closing this window.'
            Get-Content -LiteralPath $evidence | Write-Host
        }
    } finally {
        Remove-Item -LiteralPath $stage -Recurse -Force
        if (Test-Path -LiteralPath $stage) { throw 'The strict Slint staging directory still exists.' }
        Write-Output "Strict Slint staging removed: $stage"
    }
}
Write-Output 'Strict Slint staging cleaned up; Defender is enabled.'

```

Retain the transcript with the verified executable SHA-256, elevated owner, authenticated unelevated child, normal window close, IPC `Ok(())`, child exit, exact libtest pass marker, task result `0x00000000` with zero instances, temporary task removal, staging cleanup and Defender status. Remove the verification scratch folder and downloaded ZIP when finished. After abrupt interruption, recover only the printed GUID task and staging paths using the [existing cleanup procedure](slint-strict-runtime.md#3-confirm-the-result-and-clean-up).
