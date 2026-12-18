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
    # Exercise the scheduler on a disposable Windows runner. These temporary
    # least-privilege tasks run only the system shell's built-in exit command.
    $root = $scheduler.GetFolder('\')
    $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $prefix = 'Focuser-RecoveryTest-' + [guid]::NewGuid().ToString('N')
    $names = @{}
    $firstRun = @{}
    $start = (Get-Date).AddSeconds(15)
    try {
        foreach ($code in 0, 37) {
            $probe = $scheduler.NewTask(0)
            $probe.Principal.UserId = $sid
            $probe.Principal.LogonType = 3
            $probe.Principal.RunLevel = 0
            Set-StartupBatterySettings $probe.Settings
            Set-StartupRecoverySettings $probe.Settings
            $trigger = $probe.Triggers.Create(1)
            $trigger.StartBoundary = $start.ToString("yyyy-MM-dd'T'HH:mm:ss")
            $action = $probe.Actions.Create(0)
            $action.Path = Join-Path ([Environment]::SystemDirectory) 'cmd.exe'
            $action.Arguments = "/d /c exit $code"
            $name = "$prefix-$code"
            $null = $root.RegisterTaskDefinition($name, $probe, 2, $sid, $null, 3, $null)
            $names[$code] = $name
        }
        $failedTaskRetried = $false
        while ((Get-Date) -lt $start.AddMinutes(2)) {
            foreach ($code in 0, 37) {
                $probe = $root.GetTask($names[$code])
                $lastRun = [datetime] $probe.LastRunTime
                if ($lastRun -lt $start.AddSeconds(-1) -or $probe.LastTaskResult -ne $code) { continue }
                if (!$firstRun.ContainsKey($code)) {
                    if ($lastRun -ge $start.AddMinutes(1)) { throw "Missed the first execution for exit code $code." }
                    $firstRun[$code] = $lastRun
                } elseif ($lastRun -gt $firstRun[$code]) {
                    if ($code -eq 0) { throw 'Task Scheduler retried a successful exit.' }
                    $failedTaskRetried = $true
                }
            }
            if ($failedTaskRetried -and $firstRun.ContainsKey(0) -and
                (Get-Date) -ge $firstRun[0].AddSeconds(75)) { break }
            Start-Sleep -Seconds 2
        }
        if (!$firstRun.ContainsKey(0)) { throw 'The successful-exit task did not run.' }
        if (!$failedTaskRetried) { throw 'Task Scheduler did not retry the failed task.' }
        if ((Get-Date) -lt $firstRun[0].AddSeconds(75)) { throw 'The successful-exit observation window was incomplete.' }
        Write-Output 'Task Scheduler retried a failed exit and left a successful exit stopped.'
    } finally {
        foreach ($name in $names.Values) { $root.DeleteTask($name, 0) }
    }
}
