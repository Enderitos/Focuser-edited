#requires -Version 5.1
[CmdletBinding()]
param(
    [ValidateRange(1, 5)] [int] $WarmRuns = 3,
    [switch] $FirstAfterSignIn
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Confirm-Defender {
    $status = Get-MpComputerStatus
    if (!$status.AMServiceEnabled -or !$status.AntivirusEnabled -or !$status.RealTimeProtectionEnabled) {
        throw 'Microsoft Defender and real-time protection must be enabled.'
    }
}

function Get-ListenerOwner {
    $owners = @(Get-NetTCPConnection -LocalAddress 127.0.0.1 -LocalPort 17549 -State Listen |
        Select-Object -ExpandProperty OwningProcess -Unique)
    if ($owners.Count -ne 1) { throw 'Expected a single installed Focuser listener.' }
    [int] $owners[0]
}

function Confirm-Owner {
    if ((Get-ListenerOwner) -ne $ownerId) { throw 'The listener changed during capture.' }
    $current = Get-CimInstance Win32_Process -Filter "ProcessId = $ownerId"
    if (!$current -or $current.CreationDate -ne $owner.CreationDate -or
        $current.SessionId -ne $session -or $current.ExecutablePath -ine $installedExe) {
        throw 'The installed owner changed during capture.'
    }
}

function Measure-Opening([string] $Label) {
    Confirm-Owner
    Write-Host 'Close all Focuser windows normally. Leave the tray running.'
    $null = Read-Host "Press Enter to arm $Label, then use the usual tray Open Focuser action once"
    $baseline = @(Get-Process -Name focuser-ui -ErrorAction SilentlyContinue)
    if ($baseline.Count -ne 1 -or $baseline[0].Id -ne $ownerId) {
        throw 'Close all Focuser windows normally before taking a new opening sample.'
    }

    $timer = [Diagnostics.Stopwatch]::StartNew()
    $candidate = $null
    $foundMs = 0.0
    $windowMs = $null
    while ($timer.Elapsed.TotalSeconds -lt 45) {
        if (!$candidate) {
            $processes = @(Get-Process -Name focuser-ui -ErrorAction SilentlyContinue |
                Where-Object { $_.Id -ne $ownerId -and $_.SessionId -eq $session })
            $foundMs = $timer.Elapsed.TotalMilliseconds
            if ($processes.Count -gt 1) { throw 'Multiple new Focuser processes appeared.' }
            if ($processes.Count -eq 1) {
                $candidateId = $processes[0].Id
                $details = Get-CimInstance Win32_Process -Filter "ProcessId = $candidateId"
                if (!$details -or $details.SessionId -ne $session -or
                    $details.ExecutablePath -ine $installedExe -or
                    $details.CommandLine -notmatch $ownerPattern) {
                    throw 'Could not verify that the installed owner launched the new Slint child.'
                }
                $candidate = $processes[0]
            }
        }
        if ($candidate) {
            $candidate.Refresh()
            if ($candidate.HasExited) { throw 'The observed child exited before Websites was detected.' }
            if ($candidate.MainWindowHandle -ne [IntPtr]::Zero -and $candidate.MainWindowTitle -ceq 'Focuser') {
                $windowMs = $timer.Elapsed.TotalMilliseconds
                break
            }
        }
        Start-Sleep -Milliseconds 50
    }
    if ($null -eq $windowMs) { throw 'No matching Websites window was detected within 45 seconds.' }

    Confirm-Owner
    Confirm-Defender
    $observed = Read-Host 'Optional visual click-to-usable seconds (decimal point, or Enter to skip)'
    $visualMs = $null
    if ($observed) {
        [double] $seconds = 0
        if ($observed -notmatch '^\d{1,2}(\.\d{1,3})?$' -or
            ![double]::TryParse($observed, [Globalization.NumberStyles]::AllowDecimalPoint,
                [Globalization.CultureInfo]::InvariantCulture, [ref] $seconds) -or $seconds -le 0) {
            throw 'Enter a positive time in seconds, such as 1.5.'
        }
        $visualMs = [Math]::Round(1000 * $seconds)
    }
    Confirm-Owner
    $candidate.Dispose()
    [pscustomobject] @{
        Sample = $Label
        ArmToChildSeenMs = [Math]::Round($foundMs)
        ChildSeenToWindowSeenMs = [Math]::Round($windowMs - $foundMs)
        VisualClickToUsableMs = $visualMs
    }
}

$session = [Diagnostics.Process]::GetCurrentProcess().SessionId
if ($session -eq 0) { throw 'Run from the desktop session that owns the Focuser tray.' }
if (![Environment]::Is64BitProcess) { throw 'Use 64-bit Windows PowerShell.' }
$installedExe = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'Focuser Machine\focuser-ui.exe'
$ownerId = Get-ListenerOwner
$owner = Get-CimInstance Win32_Process -Filter "ProcessId = $ownerId"
if (!$owner -or $owner.ExecutablePath -ine $installedExe -or $owner.SessionId -ne $session) {
    throw 'Could not confirm the owner at the standard protected install path in this session.'
}
$ownerPattern = '(?:^|\s)--slint-child\s+\S+\s+{0}\s*$' -f $ownerId
Confirm-Defender

$results = @(
    if ($FirstAfterSignIn) { Measure-Opening 'FirstAfterSignIn' }
    for ($index = 1; $index -le $WarmRuns; $index++) { Measure-Opening "Warm$index" }
)
$results | Format-Table -AutoSize
