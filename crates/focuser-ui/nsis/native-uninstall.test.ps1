$ErrorActionPreference = 'Stop'
foreach ($source in 'native-upgrade.ps1', 'native-shortcuts.ps1') {
    $tokens = $null
    $errors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseFile(
        (Join-Path $PSScriptRoot $source), [ref] $tokens, [ref] $errors)
    if ($errors.Count) { throw ($errors -join [Environment]::NewLine) }
    foreach ($function in $ast.FindAll({
        param($node)
        $node -is [System.Management.Automation.Language.FunctionDefinitionAst]
    }, $false)) {
        . ([ScriptBlock]::Create($function.Extent.Text))
    }
}

function Assert-Rejected([scriptblock] $Action, [string] $Reason) {
    try { & $Action } catch {
        if ($_.Exception.Message -notlike "*$Reason*") { throw }
        return
    }
    throw "Expected rejection: $Reason"
}

function Assert-Events([string] $Expected) {
    if (($events -join ',') -cne $Expected) { throw "Expected $Expected, got $events." }
    $events.Clear()
}

$events = [Collections.Generic.List[string]]::new()
$record = @{ Operation = 'Uninstall'; WasRunning = $true; ResidentPid = 123; Tasks = @() }
$directory = 'install'
$journalFile = 'journal'
$previous = 'previous'
$occupied = $null
$allowShutdown = $true
$allowShortcuts = $true
$allowData = $true
function Get-SafeItem($Path) { if ($Path -ceq $occupied) { $Path } }
function Invoke-SetupProbe($Action, $Argument, $TimeoutMs) {
    switch ($Action) {
        '--native-setup-shutdown' {
            if ($Argument -ne 123) { throw 'Wrong resident PID' }
            $events.Add('shutdown')
            @{ Success = $allowShutdown; Reason = 'Active protection; unlock Focuser before retrying.' }
        }
        '--native-setup-clean-user' {
            $events.Add($Argument)
            $success = switch ($Argument) { shortcuts { $allowShortcuts } data { $allowData } default { throw 'Wrong account action' } }
            @{ Success = $success; Reason = 'Test cleanup failure' }
        }
        '--native-setup-remove-hosts' {
            $events.Add($Action)
            @{ Success = $true }
        }
        default { throw "Unexpected probe $Action" }
    }
}
function Wait-Bounded($Seconds, $Ready, $Failure) {
    if ($Seconds -ne 90 -or !(& $Ready)) { throw $Failure }
    $events.Add('wait')
}
function Get-NativeProcesses {}
function Invoke-SetupCheck($Action) {
    $events.Add($Action)
    $true
}
function Suspend-NativeTasks($Tasks) { $events.Add('suspend-watchdog-and-startup') }
function Remove-CleanTasks { $events.Add('remove-tasks') }
function Set-MachineHostRegistrations($Mode) { $events.Add("hosts-$Mode") }
function Assert-NoMachineHosts { $events.Add('verify-hosts') }
function Write-Entry($Value) {
    if ($null -ne $Value) { throw 'Expected removal of Apps & Features entry' }
    $events.Add('remove-entry')
}
function Assert-Entry($Value) { $events.Add('verify-entry') }
function Remove-SetupTree($Path) {
    if ($Path -cne $previous) { throw 'Wrong retired tree' }
    $events.Add('delete-binaries')
}

$allowShutdown = $false
Assert-Rejected { Stop-NativeForReplacement $record } 'Active protection'
Assert-Events 'shutdown'
$allowShutdown = $true
Stop-NativeForReplacement $record
Assert-Events 'shutdown,wait,--native-setup-authorized-exit,suspend-watchdog-and-startup'

$journalFile = [IO.Path]::Combine([IO.Path]::GetTempPath(), [guid]::NewGuid().ToString('N'))
Complete-Setup $record
Assert-Events 'remove-tasks,hosts-Remove,verify-hosts,--native-setup-remove-hosts,remove-entry,verify-entry,delete-binaries'
foreach ($remaining in $directory, $previous, $journalFile) {
    $occupied = $remaining
    Assert-Rejected { Complete-NativeUserRemoval $true } 'Machine removal is incomplete'
    Assert-Events ''
}
$occupied = $null
Complete-NativeUserRemoval $false
Assert-Events 'shortcuts'
Complete-NativeUserRemoval $true
Assert-Events 'shortcuts,data'
$allowShortcuts = $false
Assert-Rejected { Complete-NativeUserRemoval $true } 'Requested data removal was skipped'
Assert-Events 'shortcuts'
$allowShortcuts = $true
$allowData = $false
Assert-Rejected { Complete-NativeUserRemoval $true } 'application data may remain'
Assert-Events 'shortcuts,data'

if ($env:OS -eq 'Windows_NT') {
    $id = [guid]::NewGuid().ToString('N')
    $fixture = Join-Path ([IO.Path]::GetTempPath()) "Focuser-uninstall-$id"
    $key = "HKCU:\Software\Focuser-uninstall-test-$id"
    try {
        $programs = Join-Path $fixture 'Programs'
        $desktop = Join-Path $fixture 'Desktop'
        $null = New-Item -ItemType Directory -Path $programs, $desktop -Force
        $target = Join-Path $fixture 'focuser-ui.exe'
        $shell = New-Object -ComObject WScript.Shell
        Update-FocuserShortcuts $shell $programs $desktop $target $key '1'
        $start = Join-Path $programs 'Focuser.lnk'
        $link = Join-Path $desktop 'Focuser.lnk'
        Update-FocuserShortcuts $shell $programs $desktop $target $key 'remove'
        if ((Test-Path $start) -or (Test-Path $link)) { throw 'Owned shortcuts were left behind.' }
        $other = $shell.CreateShortcut($link)
        $other.TargetPath = Join-Path $fixture 'another-app.exe'
        $other.Save()
        Update-FocuserShortcuts $shell $programs $desktop $target $key 'remove'
        if (!(Test-Path $link)) { throw 'An unrelated shortcut was removed.' }
    } finally {
        Remove-Item -LiteralPath $fixture, $key -Recurse -Force -ErrorAction SilentlyContinue
    }
}

$wizard = Get-Content -Raw (Join-Path $PSScriptRoot 'native-test.nsi')
if ($wizard -notmatch '(?s)Function un\.onInit.*?StrCpy \$RemoveDataChoice \$\{BST_UNCHECKED\}.*?IfSilent.*?/REMOVEAPPDATA=1.*?IfErrors done.*?BST_CHECKED' -or
    $wizard -notmatch 'NSD_SetState\} \$RemoveDataCheckbox \$RemoveDataChoice' -or
    $wizard -notmatch 'NSD_GetState\} \$RemoveDataCheckbox \$RemoveDataChoice' -or
    $wizard -notmatch '(?s)Section "Uninstall".*?--native-setup-uninstall[^\r\n]+\$RemoveDataChoice.*?Goto failed.*?StrCpy \$RemovalSucceeded 1' -or
    $wizard -notmatch '(?s)Function un\.ShowRemovalCompletion.*?\$RemovalSucceeded != 1.*?Abort') {
    throw 'Removal must require an explicit opt-in to erase data and only show completion on success.'
}
Write-Output 'Native uninstall regression checks passed.'
