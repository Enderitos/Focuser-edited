param([ValidateSet('0', '1', 'remove')] [string] $Action)

$ErrorActionPreference = 'Stop'

function Set-FocuserShortcut($Shell, [string] $Path, [string] $Target, [bool] $Enabled) {
    $exists = Test-Path -LiteralPath $Path
    if (!$exists -and !$Enabled) { return }
    $link = $Shell.CreateShortcut($Path)
    if ($exists) {
        if ($link.TargetPath -ine $Target -or $link.Arguments) {
            if ($Enabled) { throw "A shortcut named Focuser already exists at $Path." }
            return
        }
        if (!$Enabled) { Remove-Item -LiteralPath $Path }
        return
    }
    $link.TargetPath = $Target
    $link.WorkingDirectory = [IO.Path]::GetDirectoryName($Target)
    $link.Description = 'Open Focuser'
    $link.Save()
}

function Update-FocuserShortcuts($Shell, [string] $Programs, [string] $Desktop,
    [string] $Target, [string] $PreferenceKey, [string] $Action) {
    if (!$Programs -or !$Desktop) { throw 'The Windows account shortcut folders are unavailable.' }
    $startLink = Join-Path $Programs 'Focuser.lnk'
    $desktopLink = Join-Path $Desktop 'Focuser.lnk'
    if ($Action -eq 'remove') {
        Set-FocuserShortcut $Shell $startLink $Target $false
        Set-FocuserShortcut $Shell $desktopLink $Target $false
        if (Test-Path -LiteralPath $PreferenceKey) {
            Remove-ItemProperty -LiteralPath $PreferenceKey -Name StartMenuInitialized -ErrorAction SilentlyContinue
        }
        return
    }
    if (!(Get-ItemProperty -LiteralPath $PreferenceKey -Name StartMenuInitialized -ErrorAction SilentlyContinue)) {
        Set-FocuserShortcut $Shell $startLink $Target $true
        if (!(Test-Path -LiteralPath $PreferenceKey)) { $null = New-Item -Path $PreferenceKey -Force }
        $null = New-ItemProperty -LiteralPath $PreferenceKey -Name StartMenuInitialized -Value 1 -PropertyType DWord -Force
    }
    Set-FocuserShortcut $Shell $desktopLink $Target ($Action -eq '1')
}

$shell = New-Object -ComObject WScript.Shell
$target = [IO.Path]::Combine([Environment]::GetFolderPath('ProgramFiles'), 'Focuser Machine\focuser-ui.exe')
$programs = [Environment]::GetFolderPath('Programs')
$desktop = [Environment]::GetFolderPath('DesktopDirectory')
Update-FocuserShortcuts $shell $programs $desktop $target 'HKCU:\Software\Focuser\NativeSetup' $Action
