$ErrorActionPreference = 'Stop'

function Test-DefenderProtection($Status) {
    return ($Status.AMServiceEnabled -and $Status.AntivirusEnabled -and $Status.RealTimeProtectionEnabled)
}

$service = Get-Service WinDefend
if ($service.Status -ne 'Running') {
    if ($service.StartType -eq 'Disabled') {
        Set-Service WinDefend -StartupType Automatic
    }
    Start-Service WinDefend
}
$status = Get-MpComputerStatus
if ((Test-DefenderProtection $status) -eq $false) {
    $status | Format-List AMServiceEnabled, AntivirusEnabled, RealTimeProtectionEnabled, AMRunningMode
    Set-MpPreference -DisableRealtimeMonitoring $false
    $deadline = (Get-Date).AddSeconds(20)
    do {
        Start-Sleep -Seconds 2
        $status = Get-MpComputerStatus
    } until ((Test-DefenderProtection $status) -or (Get-Date) -ge $deadline)
}
$status | Format-List AMServiceEnabled, AntivirusEnabled, RealTimeProtectionEnabled, AMRunningMode
if ((Test-DefenderProtection $status) -eq $false) {
    throw 'Microsoft Defender and real-time protection must be enabled.'
}
