# Exercise the Slint launch from a real highest-privilege interactive task.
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
$log = Join-Path $env:RUNNER_TEMP "$name.log"
$trace = Join-Path $env:RUNNER_TEMP "$name.trace"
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
    do {
        $task = $root.GetTask($name)
        if ($task.State -eq 3 -and $task.GetInstances(0).Count -eq 0 -and
            $task.LastTaskResult -ne 0x41303) { break }
        Start-Sleep -Milliseconds 500
    } while ((Get-Date) -lt $deadline)
    if (Test-Path -LiteralPath $log) { Get-Content -LiteralPath $log }
    foreach ($role in 'owner', 'child') {
        $diagnostic = [IO.Path]::ChangeExtension($trace, "$role.log")
        if (Test-Path -LiteralPath $diagnostic) {
            Write-Output "Scheduled Slint $role diagnostics"
            Get-Content -LiteralPath $diagnostic
        }
    }
    if ($task.LastTaskResult -ne 0 -or !(Test-Path -LiteralPath $log) -or
        !(Select-String -LiteralPath $log -SimpleMatch 'ok platform::slint_process::tests::scheduled_owner_opens_unelevated_slint_window')) {
        throw ('Scheduled Slint launch test failed (task result 0x{0:X8}).' -f [int] $task.LastTaskResult)
    }
} finally {
    $task.Stop(0)
    $root.DeleteTask($name, 0)
}
