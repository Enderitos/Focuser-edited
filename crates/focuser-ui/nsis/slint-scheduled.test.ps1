# Exercise the Slint launch from a real highest-privilege interactive task.
param(
    [switch] $ReportHostedShellLimitation,
    [string] $ExecutablePath,
    [ValidatePattern('^[0-9a-fA-F]{64}$')]
    [string] $ExpectedSha256
)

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
    $action = $definition.Actions.Create(0)
    $action.Path = $Executable
    $action.WorkingDirectory = Split-Path -Parent $action.Path
    $action.Arguments = '--ignored --exact platform::slint_process::tests::scheduled_owner_opens_unelevated_slint_window --logfile "{0}" --skip "{1}"' -f $log, $trace

    $task = $root.RegisterTaskDefinition($name, $definition, 2, $sid, $null, 3, $null)
    if ($ExecutablePath) { Write-Output "Strict Slint task: $name" }
    try {
        if ($ExecutablePath) {
            $registered = $root.GetTask($name).Definition
            $account = [string] $registered.Principal.UserId
            $registeredSid = if ($account -match '^S-1-') { $account } else {
                [Security.Principal.NTAccount]::new($account).Translate(
                    [Security.Principal.SecurityIdentifier]).Value
            }
            if ($registeredSid -cne $sid -or $registered.Principal.LogonType -ne 3 -or
                $registered.Principal.RunLevel -ne 1 -or $registered.Triggers.Count -ne 0 -or
                !$registered.Settings.Enabled -or !$registered.Settings.AllowDemandStart -or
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
        $null = $task.Run($null)
        $deadline = (Get-Date).AddSeconds(60)
        $completed = $false
        do {
            $task = $root.GetTask($name)
            if ($task.State -eq 3 -and $task.GetInstances(0).Count -eq 0 -and
                $task.LastTaskResult -ne 0x41303) {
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

if (!$ExecutablePath) {
    $messages = cargo test --locked --release --target x86_64-pc-windows-msvc -p focuser-ui --no-default-features --features native-slint --bin focuser-ui --no-run --message-format=json
    if ($LASTEXITCODE -ne 0) { throw 'Could not compile the Slint test executable.' }
    $executables = @($messages | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object {
        $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'focuser-ui' -and $_.profile.test -and $_.executable
    })
    if ($executables.Count -ne 1) { throw 'Expected one Slint test executable.' }
    $temp = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { [IO.Path]::GetTempPath() }
    Invoke-ScheduledSlintTest $executables[0].executable $temp
    return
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

    Invoke-ScheduledSlintTest $exe $diagnostics
    Confirm-DefenderEnabled
} finally {
    Remove-Item -LiteralPath $stage -Recurse -Force
    if (Test-Path -LiteralPath $stage) { throw 'The strict Slint staging directory still exists.' }
}
Write-Output 'Strict Slint staging cleaned up; Defender is enabled.'
