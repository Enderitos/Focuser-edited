param([switch] $ExerciseRecovery)

$ErrorActionPreference = 'Stop'
$tokens = $null
$errors = $null
$source = Join-Path $PSScriptRoot 'machine-startup.ps1'
$ast = [System.Management.Automation.Language.Parser]::ParseFile($source, [ref] $tokens, [ref] $errors)
if ($errors.Count) { throw ($errors -join [Environment]::NewLine) }
foreach ($name in 'Assert-NoRunningFocuser', 'Assert-StartupTaskIdle', 'Suspend-FocuserTasks',
    'Resolve-AccountSid', 'Set-StartupBatterySettings', 'Assert-StartupBatterySettings',
    'Set-StartupSchedule', 'Assert-StartupSchedule',
    'Set-RecoverySchedule', 'Assert-RecoverySchedule', 'Assert-RecoveryActive',
    'Get-TaskGrantMasks', 'Assert-ProtectedTaskAcl', 'Confirm-RegisteredTaskAcl') {
    $function = $ast.Find({
        param($node)
        $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and
            $node.Name -eq $name
    }, $false)
    if ($null -eq $function) { throw "Missing startup helper: $name" }
    . ([ScriptBlock]::Create($function.Extent.Text))
}

function New-TestProcess([uint32] $Id, [string] $Path) {
    $process = [pscustomobject] @{ Id = $Id; MainModule = @{ FileName = $Path }; Disposed = $false }
    $process | Add-Member -MemberType ScriptMethod -Name Dispose -Value { $this.Disposed = $true }
    return $process
}

$legacy = 'C:\Users\Test\AppData\Local\Programs\Focuser\focuser-ui.exe'
$installed = 'C:\Program Files\Focuser Machine\focuser-ui.exe'
$maintenance = New-TestProcess 101 $installed
$other = New-TestProcess 103 'C:\Other\focuser-ui.exe'
Assert-NoRunningFocuser @($maintenance, $other) 101 $legacy $installed
if (!$maintenance.Disposed -or !$other.Disposed) { throw 'Process handles were not released.' }

foreach ($path in $legacy, $installed) {
    $running = New-TestProcess 202 $path
    $blocked = $false
    try {
        Assert-NoRunningFocuser @($maintenance, $running) 101 $legacy $installed
    } catch {
        if ($_.Exception.Message -cne 'Quit Focuser from its tray before retrying installation or uninstall.') { throw }
        $blocked = $true
    }
    if (!$blocked -or !$running.Disposed) { throw "Genuine running instance was not rejected and disposed: $path" }
}
Write-Output 'Maintenance PID is ignored and genuine running instances are rejected.'

$task = [pscustomobject] @{ State = 3; Instances = 0 }
$task | Add-Member -MemberType ScriptMethod -Name GetInstances -Value {
    param($Flags)
    if ($Flags -ne 0) { throw 'Unexpected GetInstances flags.' }
    return @{ Count = $this.Instances }
}
Assert-StartupTaskIdle $task
foreach ($case in @(@{ State = 2; Instances = 0 }, @{ State = 4; Instances = 1 }, @{ State = 1; Instances = 1 })) {
    $task.State = $case.State
    $task.Instances = $case.Instances
    $blocked = $false
    try {
        Assert-StartupTaskIdle $task
    } catch {
        if ($_.Exception.Message -cne 'Focuser startup is running or queued. Retry after Focuser has quit.') { throw }
        $blocked = $true
    }
    if (!$blocked) { throw "Maintenance accepted a queued or running task (state $($task.State))." }
}
$task.Instances = 0
Assert-StartupTaskIdle $task
Write-Output 'Maintenance rejects a queued or running startup task, even when it is disabled.'

function Get-VerifiedTask($Task, [switch] $Recovery) {
    if ([bool] $Recovery -ne $Task.IsRecovery) { throw 'Wrong task was verified.' }
    $Task.Target
}

$journal = [pscustomobject] @{ Values = @{} }
$journal | Add-Member ScriptMethod GetValue {
    param($Name, $Default)
    if ($this.Values.ContainsKey($Name)) { return $this.Values[$Name] }
    return $Default
}
$journal | Add-Member ScriptMethod SetValue {
    param($Name, $Value, $Kind)
    if ($Kind -ne 'DWord') { throw 'Unexpected journal value kind.' }
    $this.Values[$Name] = $Value
}
$journal | Add-Member ScriptMethod DeleteValue { param($Name, $MissingError) $this.Values.Remove($Name) }
function New-MaintenanceTask([bool] $Enabled, [bool] $Recovery, [bool] $Race) {
    $task = [pscustomobject] @{
        State = 3; Enabled = $Enabled; IsRecovery = $Recovery; Target = $installed; Race = $Race
    }
    $task | Add-Member ScriptMethod GetInstances {
        param($Flags)
        return @{ Count = [int] ($this.Race -and !$this.Enabled) }
    }
    return $task
}
$checker = New-MaintenanceTask $true $true $true
$startup = New-MaintenanceTask $false $false $false
$pair = @(
    @{ Task = $checker; Target = $installed; Recovery = $true; Preference = 'recovery' },
    @{ Task = $startup; Target = $installed; Recovery = $false; Preference = 'startup' }
)
$blocked = $false
try {
    Suspend-FocuserTasks $pair $journal $PID $legacy $installed
} catch {
    if ($_.Exception.Message -cne 'Focuser startup is running or queued. Retry after Focuser has quit.') { throw }
    $blocked = $true
}
if (!$blocked -or !$checker.Enabled -or $startup.Enabled -or $journal.Values.Count -ne 0) {
    throw 'Maintenance did not roll back both tasks when the checker raced the disable.'
}
$checker.Race = $false
Suspend-FocuserTasks $pair $journal $PID $legacy $installed
if ($checker.Enabled -or $startup.Enabled -or $journal.Values['recovery'] -ne 1 -or $journal.Values['startup'] -ne 0) {
    throw 'Maintenance failed to disable both tasks and preserve their enabled preferences.'
}
Write-Output 'Maintenance disables both tasks and preserves preferences when a recovery check races it.'

# Exercise the Windows task definition without registering or running a task.
$scheduler = [Activator]::CreateInstance([type]::GetTypeFromProgID('Schedule.Service'))
$scheduler.Connect()
$definition = $scheduler.NewTask(0)
$settings = $definition.Settings
$settings.DisallowStartIfOnBatteries = $true
$settings.StopIfGoingOnBatteries = $true
Set-StartupBatterySettings $settings
Assert-StartupBatterySettings $definition.Settings

foreach ($property in 'DisallowStartIfOnBatteries', 'StopIfGoingOnBatteries') {
    $settings.$property = $true
    $rejected = $false
    try {
        Assert-StartupBatterySettings $definition.Settings
    } catch {
        if ($_.Exception.Message -cne 'The startup task did not retain the requested battery settings.') { throw }
        $rejected = $true
    }
    if (!$rejected) { throw "Read-back incorrectly accepted $property." }
    $settings.$property = $false
}
Assert-StartupBatterySettings $definition.Settings
Write-Output 'Both battery settings are applied and a mismatch in either value is rejected.'

# Validate that Windows round-trips the timed check's minute cadence and
# battery options. The ordinary startup definition remains logon-triggered.
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$startup = $scheduler.NewTask(0)
Set-StartupSchedule $startup $sid
$startupAction = $startup.Actions.Create(0)
$startupAction.Path = $installed
$readBack = $scheduler.NewTask(0)
$readBack.XmlText = $startup.XmlText
Assert-StartupSchedule $readBack $sid
foreach ($change in @(
    { $readBack.Triggers.Item(1).Enabled = $false },
    { $readBack.Settings.MultipleInstances = 0 },
    { $readBack.Settings.ExecutionTimeLimit = 'PT1M' }
)) {
    $readBack.XmlText = $startup.XmlText
    & $change
    $rejected = $false
    try {
        Assert-StartupSchedule $readBack $sid
    } catch {
        if ($_.Exception.Message -cne 'The startup task did not retain its interactive logon schedule.') { throw }
        $rejected = $true
    }
    if (!$rejected) { throw 'Read-back accepted an altered startup definition.' }
}
Write-Output 'Windows retains the single interactive logon trigger and both battery settings.'

Set-RecoverySchedule $definition
$action = $definition.Actions.Create(0)
$action.Path = Join-Path ([Environment]::SystemDirectory) 'cmd.exe'
$action.Arguments = '/d /c exit 0'
$readBack = $scheduler.NewTask(0)
$readBack.XmlText = $definition.XmlText
Assert-RecoverySchedule $readBack
$readBack.Triggers.Item(1).Repetition.Interval = 'PT2M'
$rejected = $false
try {
    Assert-RecoverySchedule $readBack
} catch {
    if ($_.Exception.Message -cne 'The recovery task did not retain its one-minute check schedule.') { throw }
    $rejected = $true
}
if (!$rejected) { throw 'Read-back incorrectly accepted a different recovery interval.' }
Write-Output 'Windows retains the one-minute recovery schedule and battery settings.'

# Retiring an older installation must accept its known logon-only definition.
$old = $scheduler.NewTask(0)
$oldTrigger = $old.Triggers.Create(9)
$oldTrigger.UserId = $sid
$oldTrigger.Repetition.Interval = 'PT1M'
$old.Settings.MultipleInstances = 2
$old.Settings.ExecutionTimeLimit = 'PT1M'
Set-StartupBatterySettings $old.Settings
Assert-RecoverySchedule $old -ForRetirement
$rejected = $false
try {
    Assert-RecoverySchedule $old
} catch {
    if ($_.Exception.Message -cne 'The recovery task did not retain its one-minute check schedule.') { throw }
    $rejected = $true
}
if (!$rejected) { throw 'Accepted a logon-only definition for a new recovery task.' }

function Wait-RecoveryCheckCompleted($Root, [string] $Name, [datetime] $After) {
    $deadline = (Get-Date).AddSeconds(28)
    do {
        $task = $Root.GetTask($Name)
        if ([datetime] $task.LastRunTime -gt $After -and $task.State -eq 3 -and $task.GetInstances(0).Count -eq 0) {
            if ($task.LastTaskResult -ne 0) { throw "The one-shot check failed: $($task.LastTaskResult)." }
            return $task
        }
        Start-Sleep -Milliseconds 250
    } while ((Get-Date) -lt $deadline)
    throw "The one-shot check did not return to Ready. State=$($task.State), result=$($task.LastTaskResult)."
}

function Test-RecoveryTaskLifecycle($Scheduler, [string] $UserSid) {
    $root = $Scheduler.GetFolder('\')
    $name = 'Focuser-Recovery-Lifecycle-' + [guid]::NewGuid().ToString('N')
    $directory = Split-Path $installed
    $startupKey = 'HKLM:\SOFTWARE\FocuserMachine\Startup'
    if ((Test-Path -LiteralPath $directory) -or (Test-Path -LiteralPath $startupKey)) {
        throw 'The lifecycle test requires a disposable Windows runner without Focuser installed.'
    }
    $binary = (Resolve-Path 'target/x86_64-pc-windows-msvc/release/focuser-ui.exe').Path
    # Run the real binary from its expected Program Files path, with no
    # recorded failure, using an isolated task and the production task ACL.
    $null = New-Item -ItemType Directory -Path $directory
    $registered = $null
    try {
        Copy-Item -LiteralPath $binary -Destination $installed
        $definition = $Scheduler.NewTask(0)
        $definition.Principal.UserId = $UserSid
        $definition.Principal.LogonType = 3
        $definition.Principal.RunLevel = 1
        $definition.Settings.Enabled = $false
        Set-StartupBatterySettings $definition.Settings
        Set-RecoverySchedule $definition
        $action = $definition.Actions.Create(0)
        $action.Path = $installed
        $action.Arguments = '--recovery-check'
        $action.WorkingDirectory = $directory
        $acl = "O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;$UserSid)"
        $beforeRegistration = (Get-Date).AddSeconds(-1)
        $registered = $root.RegisterTaskDefinition($name, $definition, 18, $UserSid, $null, 3, $acl)
        $null = Confirm-RegisteredTaskAcl $registered $acl
        $registered.Enabled = $true
        $task = $root.GetTask($name)
        Assert-RecoverySchedule $task.Definition
        Assert-ProtectedTaskAcl $acl ($task.GetSecurityDescriptor(5))
        Assert-RecoveryActive $task
        $first = Wait-RecoveryCheckCompleted $root $name $beforeRegistration
        $scheduledRun = [datetime] $first.LastRunTime
        Assert-RecoveryActive $first
        $spacing = ([datetime] $first.NextRunTime - $scheduledRun).TotalSeconds
        if ($spacing -lt 50 -or $spacing -gt 65) {
            throw "The next periodic check is not one minute after the preceding one ($spacing seconds)."
        }
        Start-Sleep -Seconds 1 # LastRunTime has second-level resolution.
        $null = $first.Run($null)
        $manual = Wait-RecoveryCheckCompleted $root $name $scheduledRun
        Assert-RecoveryActive $manual
        Write-Output 'The real checker ran without a new sign-in and returned to Ready after scheduled and manual checks.'
    } finally {
        if ($null -ne $registered) {
            $registered.Enabled = $false
            if ($registered.GetInstances(0).Count -ne 0) { $registered.Stop(0) }
            $root.DeleteTask($name, 0)
        }
        if (Test-Path -LiteralPath $installed) { Remove-Item -LiteralPath $installed }
        Remove-Item -LiteralPath $directory
    }
}

if ($ExerciseRecovery) {
    Test-RecoveryTaskLifecycle $scheduler $sid
    # Baseline: https://github.com/Enderitos/Focuser-edited/actions/runs/50386069836
    # RestartOnFailure retried a missing executable, but neither a nonzero
    # exit nor a native abort. Both failures must relaunch through the new Rust
    # recovery decision and Task Scheduler RunEx path.
    $root = $scheduler.GetFolder('\')
    $prefix = 'Focuser-RecoveryTest-' + [guid]::NewGuid().ToString('N')
    $directory = Join-Path ([IO.Path]::GetTempPath()) $prefix
    $null = New-Item -ItemType Directory -Path $directory
    $executable = Join-Path $directory 'startup-recovery-probe.exe'
    $cases = @(
        @{ Mode = 'clean'; Expected = '00000000'; Launches = 1 },
        @{ Mode = 'nonzero'; Expected = '00000025'; Launches = 2 },
        @{ Mode = 'abort'; Expected = 'C0000409'; Launches = 2 },
        @{ Mode = 'end-task'; Launches = 2 },
        @{ Mode = 'absent'; Expected = '00041303'; Launches = 0 },
        @{ Mode = 'install'; Expected = '00041303'; Launches = 1 }
    )
    $names = @()
    try {
        rustc --edition 2024 --target x86_64-pc-windows-msvc (Join-Path $PSScriptRoot 'startup-recovery-probe.rs') -o $executable
        if ($LASTEXITCODE -ne 0) { throw 'Could not compile the native startup recovery probe.' }
        $start = (Get-Date).AddSeconds(12)
        foreach ($case in $cases) {
            $probe = $scheduler.NewTask(0)
            $probe.Principal.UserId = $sid
            $probe.Principal.LogonType = 3
            $probe.Principal.RunLevel = if ($case.Mode -eq 'install') { 1 } else { 0 }
            $probe.Settings.MultipleInstances = 2
            Set-StartupBatterySettings $probe.Settings
            if ($case.Mode -eq 'install') {
                $trigger = $probe.Triggers.Create(9)
                $trigger.UserId = $sid
            } else {
                $trigger = $probe.Triggers.Create(1)
                $boundary = if ($case.Mode -eq 'absent') { $start.AddHours(1) } else { $start }
                $trigger.StartBoundary = $boundary.ToString("yyyy-MM-dd'T'HH:mm:ss")
            }
            $case.Name = "$prefix-$($case.Mode)"
            $case.Marker = Join-Path $directory "$($case.Mode).log"
            $action = $probe.Actions.Create(0)
            $action.Path = $executable
            $mode = if ($case.Mode -in 'absent', 'install') { 'clean' } else { $case.Mode }
            $action.Arguments = '{0} "{1}"' -f $mode, $case.Marker
            $null = $root.RegisterTaskDefinition($case.Name, $probe, 2, $sid, $null, 3, $null)
            $names += $case.Name
        }
        foreach ($case in $cases) {
            $deadline = $start.AddSeconds(35)
            do {
                $probe = $root.GetTask($case.Name)
                $result = '{0:X8}' -f [int] $probe.LastTaskResult
                $launches = 0
                if (Test-Path -LiteralPath $case.Marker) {
                    $records = @(Get-Content -LiteralPath $case.Marker)
                    $launches = $records.Count
                    if ($launches -eq 1) { $case.Session = ($records[0] -split ' ')[1] }
                }
                $initialLaunches = if ($case.Mode -in 'absent', 'install') { 0 } else { 1 }
                if ($case.Mode -eq 'end-task' -and $launches -eq 1) {
                    $identity = $records[0] -split ' '
                    if (!$case.Terminated) {
                        $process = Get-Process -Id ([int] $identity[0])
                        if ($process.Path -ine $executable -or $process.SessionId -ne [int] $identity[1] -or
                            $process.StartTime.ToFileTimeUtc() -ne [long] $identity[2]) {
                            throw 'End Task fixture identity mismatch.'
                        }
                        Stop-Process -InputObject $process -Force
                        $case.Terminated = $true
                    } elseif ($probe.State -eq 3 -and $probe.GetInstances(0).Count -eq 0) {
                        break
                    }
                } elseif ($result -eq $case.Expected -and $launches -eq $initialLaunches) { break }
                Start-Sleep -Seconds 1
            } while ((Get-Date) -lt $deadline)
            Write-Output "$($case.Mode) initial launches=$launches result=0x$result"
            if ($case.Mode -eq 'end-task') {
                if (!$case.Terminated -or $probe.State -ne 3 -or $launches -ne 1) {
                    throw 'End Task fixture did not terminate and return to Ready.'
                }
            } elseif ($result -ne $case.Expected -or $launches -ne $initialLaunches) {
                throw "Unexpected initial result from the $($case.Mode) probe."
            }
        }

        # Exercise the production process identity, recovery policy and RunEx.
        # Scoped fixture names only exist in the test build.
        $sessions = @($cases | Where-Object { $_.Mode -notin 'absent', 'install' } | ForEach-Object { $_.Session } | Sort-Object -Unique)
        if ($sessions.Count -ne 1 -or $sessions[0] -notmatch '^[1-9][0-9]*$') {
            throw 'Recovery probes did not start in the same interactive Windows session.'
        }
        $env:FOCUSER_CI_RECOVERY_TASK_PREFIX = $prefix
        $env:FOCUSER_CI_RECOVERY_SESSION_ID = $sessions[0]
        try {
            cargo test --locked --release --target x86_64-pc-windows-msvc -p focuser-ui --no-default-features --features native-slint --bin focuser-ui -- platform::startup_recovery::tests::scheduled_probe_recovery --exact --ignored --nocapture
            if ($LASTEXITCODE -ne 0) { throw 'Rust recovery integration test failed.' }
        } finally {
            Remove-Item Env:\FOCUSER_CI_RECOVERY_TASK_PREFIX, Env:\FOCUSER_CI_RECOVERY_SESSION_ID
        }
        $deadline = (Get-Date).AddSeconds(30)
        do {
            $allFinished = $true
            foreach ($case in $cases) {
                $case.Observed = 0
                if (Test-Path -LiteralPath $case.Marker) {
                    $case.Observed = @(Get-Content -LiteralPath $case.Marker).Count
                }
                $case.Running = $root.GetTask($case.Name).State -in 2, 4
                if ($case.Observed -lt $case.Launches -or $case.Running) { $allFinished = $false }
            }
            if ($allFinished) { break }
            Start-Sleep -Seconds 1
        } while ((Get-Date) -lt $deadline)
        foreach ($case in $cases) {
            Write-Output "$($case.Mode) final launches=$($case.Observed)"
            if ($case.Observed -ne $case.Launches -or $case.Running) {
                throw "Unexpected launch count or task state for the $($case.Mode) recovery probe."
            }
        }
    } finally {
        foreach ($name in $names) { $root.DeleteTask($name, 0) }
        Remove-Item -LiteralPath $directory -Recurse
    }
}
