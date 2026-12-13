$ErrorActionPreference = 'Stop'
$tokens = $null
$errors = $null
$source = Join-Path $PSScriptRoot 'machine-startup.ps1'
$ast = [System.Management.Automation.Language.Parser]::ParseFile($source, [ref] $tokens, [ref] $errors)
if ($errors.Count) { throw ($errors -join [Environment]::NewLine) }
foreach ($name in 'Assert-NoRunningFocuser', 'Set-StartupBatterySettings', 'Assert-StartupBatterySettings') {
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

# Exercise Windows' task definition without registering or running any task.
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
