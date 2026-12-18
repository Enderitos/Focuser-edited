param([switch] $ExerciseRecovery)

$ErrorActionPreference = 'Stop'
$tokens = $null
$errors = $null
$source = Join-Path $PSScriptRoot 'machine-startup.ps1'
$ast = [System.Management.Automation.Language.Parser]::ParseFile($source, [ref] $tokens, [ref] $errors)
if ($errors.Count) { throw ($errors -join [Environment]::NewLine) }
foreach ($name in 'Assert-NoRunningFocuser', 'Assert-StartupTaskIdle',
    'Set-StartupBatterySettings', 'Assert-StartupBatterySettings',
    'Set-StartupRecoverySettings', 'Assert-StartupRecoverySettings') {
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

# Exercise Windows' task definition without registering or running any task.
$scheduler = [Activator]::CreateInstance([type]::GetTypeFromProgID('Schedule.Service'))
$scheduler.Connect()
$definition = $scheduler.NewTask(0)
$settings = $definition.Settings
$settings.DisallowStartIfOnBatteries = $true
$settings.StopIfGoingOnBatteries = $true
Set-StartupBatterySettings $settings
Set-StartupRecoverySettings $settings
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

# Check the Windows task definition after serialization and import.
$action = $definition.Actions.Create(0)
$action.Path = Join-Path ([Environment]::SystemDirectory) 'cmd.exe'
$action.Arguments = '/d /c exit 0'
$readBack = $scheduler.NewTask(0)
$readBack.XmlText = $definition.XmlText
Assert-StartupBatterySettings $readBack.Settings
Assert-StartupRecoverySettings $readBack.Settings
foreach ($case in @(
    @{ Property = 'RestartInterval'; Value = 'PT2M' },
    @{ Property = 'RestartCount'; Value = 4 },
    @{ Property = 'MultipleInstances'; Value = 0 }
)) {
    $settings.($case.Property) = $case.Value
    $rejected = $false
    try {
        Assert-StartupRecoverySettings $definition.Settings
    } catch {
        if ($_.Exception.Message -cne 'The startup task did not retain the requested recovery settings.') { throw }
        $rejected = $true
    }
    if (!$rejected) { throw "Read-back incorrectly accepted a different $($case.Property)." }
    Set-StartupRecoverySettings $settings
}
Write-Output 'Windows retains three one-minute retries and ignores overlapping launches.'

if ($ExerciseRecovery) {
    # The probes run at least privilege on a disposable Windows runner. Each
    # process records its launch before exiting, independently of the task result.
    $root = $scheduler.GetFolder('\')
    $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $prefix = 'Focuser-RecoveryTest-' + [guid]::NewGuid().ToString('N')
    $directory = Join-Path ([IO.Path]::GetTempPath()) $prefix
    $null = New-Item -ItemType Directory -Path $directory
    $executable = Join-Path $directory 'startup-recovery-probe.exe'
    $missingExecutable = Join-Path $directory 'launch-control.exe'
    $clean = @{ Name = 'clean'; Mode = 'clean' }
    $nonzero = @{ Name = 'nonzero'; Mode = 'nonzero' }
    $abort = @{ Name = 'abort'; Mode = 'abort' }
    $launchControl = @{ Name = 'launch-control'; Mode = 'clean' }
    $cases = @($clean, $nonzero, $abort, $launchControl)
    $registeredNames = @()
    try {
        rustc --edition 2024 --target x86_64-pc-windows-msvc (Join-Path $PSScriptRoot 'startup-recovery-probe.rs') -o $executable
        if ($LASTEXITCODE -ne 0) { throw 'Could not compile the native startup recovery probe.' }
        $start = (Get-Date).AddSeconds(25)
        Write-Output "Testing recovery on Windows $([Environment]::OSVersion.Version), trigger $($start.ToString('o'))."
        foreach ($case in $cases) {
            $probe = $scheduler.NewTask(0)
            $probe.Principal.UserId = $sid
            $probe.Principal.LogonType = 3
            $probe.Principal.RunLevel = 0
            $probe.Settings.ExecutionTimeLimit = 'PT0S'
            Set-StartupBatterySettings $probe.Settings
            Set-StartupRecoverySettings $probe.Settings
            $trigger = $probe.Triggers.Create(1)
            $trigger.StartBoundary = $start.ToString("yyyy-MM-dd'T'HH:mm:ss")
            $case.TaskName = "$prefix-$($case.Name)"
            $case.Marker = Join-Path $directory "$($case.Name).log"
            $case.Launches = 0
            $case.SawExpectedResult = $false
            $action = $probe.Actions.Create(0)
            $action.Path = if ($case.Name -eq 'launch-control') { $missingExecutable } else { $executable }
            $action.Arguments = '{0} "{1}"' -f $case.Mode, $case.Marker
            $registered = $root.RegisterTaskDefinition($case.TaskName, $probe, 2, $sid, $null, 3, $null)
            $registeredNames += $case.TaskName
            Assert-StartupBatterySettings $registered.Definition.Settings
            Assert-StartupRecoverySettings $registered.Definition.Settings
        }
        $cleanObservedAt = $null
        while ((Get-Date) -lt $start.AddSeconds(150)) {
            foreach ($case in $cases) {
                $probe = $root.GetTask($case.TaskName)
                $lastRun = [datetime] $probe.LastRunTime
                $result = '{0:X8}' -f [int] $probe.LastTaskResult
                $state = $probe.State
                if (Test-Path -LiteralPath $case.Marker) {
                    $case.Launches = @(Get-Content -LiteralPath $case.Marker).Count
                }
                $snapshot = "launches=$($case.Launches) state=$state lastRun=$($lastRun.ToString('o')) result=0x$result"
                if ($case.Snapshot -ne $snapshot) {
                    Write-Output "$($case.Name) $snapshot"
                    $case.Snapshot = $snapshot
                }
                switch ($case.Name) {
                    'clean' {
                        if ($case.Launches -gt 0 -and $result -eq '00000000' -and !$cleanObservedAt) {
                            $cleanObservedAt = Get-Date
                        }
                    }
                    'nonzero' {
                        if ($result -in '00000025', '80070025') { $case.SawExpectedResult = $true }
                    }
                    'abort' {
                        # The pinned x64 Rust toolchain implements abort with
                        # fast-fail, which reports STATUS_STACK_BUFFER_OVERRUN.
                        if ($result -in 'C0000409', 'D0000409') { $case.SawExpectedResult = $true }
                    }
                    'launch-control' {
                        # Restore the executable after Windows reports it
                        # missing. Only the scheduler can start it afterward.
                        if (!$case.SawExpectedResult -and $result -in '80070002', '00000002') {
                            Copy-Item -LiteralPath $executable -Destination $missingExecutable
                            $case.SawExpectedResult = $true
                        }
                    }
                }
            }
            if ($cleanObservedAt -and (Get-Date) -ge $cleanObservedAt.AddSeconds(75) -and
                $nonzero.Launches -ge 2 -and $abort.Launches -ge 2 -and $launchControl.Launches -ge 1) { break }
            Start-Sleep -Seconds 2
        }
        if (!$launchControl.SawExpectedResult) {
            Write-Warning 'Launch-failure control did not report the expected missing executable.'
        } elseif ($launchControl.Launches -eq 0) {
            Write-Warning 'Launch-failure control was not retried after its executable became available.'
        } else {
            Write-Output 'Launch-failure control confirmed that this runner retried a failed launch.'
        }
        $failures = @()
        if (!$cleanObservedAt) { $failures += 'Clean-exit probe did not successfully complete.' }
        elseif ((Get-Date) -lt $cleanObservedAt.AddSeconds(75)) { $failures += 'Clean-exit observation window was incomplete.' }
        if ($clean.Launches -gt 1) { $failures += 'Task Scheduler retried a successful exit.' }
        foreach ($case in $nonzero, $abort) {
            if ($case.Launches -eq 0) {
                $failures += "$($case.Name) probe never launched."
            } elseif (!$case.SawExpectedResult) {
                $failures += "$($case.Name) probe never reported the expected failure result."
            } elseif ($case.Launches -lt 2) {
                $failures += "Task Scheduler did not retry the $($case.Name) probe."
            }
        }
        if ($failures.Count) { throw ($failures -join ' ') }
        Write-Output 'Task Scheduler retried both a nonzero exit and a native abort and left a successful exit stopped.'
    } finally {
        foreach ($name in $registeredNames) { $root.DeleteTask($name, 0) }
        Remove-Item -LiteralPath $directory -Recurse
    }
}
