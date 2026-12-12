$ErrorActionPreference = 'Stop'
$tokens = $null
$errors = $null
$source = Join-Path $PSScriptRoot 'machine-startup.ps1'
$ast = [System.Management.Automation.Language.Parser]::ParseFile($source, [ref] $tokens, [ref] $errors)
if ($errors.Count) { throw ($errors -join [Environment]::NewLine) }
$guard = $ast.Find({
    param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and
        $node.Name -eq 'Assert-NoRunningFocuser'
}, $false)
if ($null -eq $guard) { throw 'Missing process guard.' }
. ([ScriptBlock]::Create($guard.Extent.Text))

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
