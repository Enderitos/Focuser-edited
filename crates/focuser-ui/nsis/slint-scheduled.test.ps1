# Exercise the Slint launch from a real highest-privilege interactive task.
param([switch] $ReportHostedShellLimitation)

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
$messages = cargo test --locked --release --target x86_64-pc-windows-msvc -p focuser-ui --no-default-features --features native-slint --bin focuser-ui --no-run --message-format=json
if ($LASTEXITCODE -ne 0) { throw 'Could not compile the Slint test executable.' }
$executables = @($messages | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object {
    $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'focuser-ui' -and $_.profile.test -and $_.executable
})
if ($executables.Count -ne 1) { throw 'Expected one Slint test executable.' }

$scheduler = New-Object -ComObject 'Schedule.Service'
$scheduler.Connect()
$root = $scheduler.GetFolder('\')
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$name = 'Focuser-SlintTest-' + [guid]::NewGuid().ToString('N')
$temp = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { [IO.Path]::GetTempPath() }
$log = Join-Path $temp "$name.log"
$trace = Join-Path $temp "$name.trace"
$definition = $scheduler.NewTask(0)
$definition.Principal.UserId = $sid
$definition.Principal.LogonType = 3 # Interactive token, as in the installed startup task.
$definition.Principal.RunLevel = 1 # Highest available.
$definition.Settings.ExecutionTimeLimit = 'PT1M'
$action = $definition.Actions.Create(0)
$action.Path = $executables[0].executable
$action.WorkingDirectory = Split-Path -Parent $action.Path
$action.Arguments = '--ignored --exact platform::slint_process::tests::scheduled_owner_opens_unelevated_slint_window --logfile "{0}" --skip "{1}"' -f $log, $trace

$task = $root.RegisterTaskDefinition($name, $definition, 2, $sid, $null, 3, $null)
try {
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
        if (Test-Path -LiteralPath $diagnostic) {
            Write-Output "Scheduled Slint $role diagnostics"
            $lines = @(Get-Content -LiteralPath $diagnostic)
            $lines
            if ($role -ceq 'owner') { $ownerLog = $lines }
        }
    }
    $outcome = Get-ScheduledSlintOutcome $completed $task.LastTaskResult $testLog $ownerLog
    if ($outcome -ceq 'Passed') {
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
    $task.Stop(0)
    $root.DeleteTask($name, 0)
}
