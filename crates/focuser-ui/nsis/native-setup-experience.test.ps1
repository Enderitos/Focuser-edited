$ErrorActionPreference = 'Stop'

foreach ($source in 'native-shortcuts.ps1', 'native-upgrade.ps1') {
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

# A real shell link and an isolated, disposable preference key.
if ($env:OS -eq 'Windows_NT') {
    $id = [guid]::NewGuid().ToString('N')
    $fixture = Join-Path ([IO.Path]::GetTempPath()) "Focuser-shortcuts-$id"
    $key = "HKCU:\Software\Focuser-shortcut-test-$id"
    $programs = Join-Path $fixture 'Programs'
    $desktop = Join-Path $fixture 'Desktop'
    $startLink = Join-Path $programs 'Focuser.lnk'
    $desktopLink = Join-Path $desktop 'Focuser.lnk'
    $target = Join-Path $fixture 'focuser-ui.exe'
    $shell = New-Object -ComObject WScript.Shell
    try {
        $null = New-Item -ItemType Directory -Path $programs, $desktop -Force
        $null = New-Item -ItemType File -Path $target
        Update-FocuserShortcuts $shell $programs $desktop $target $key '0'
        if (!(Test-Path $startLink) -or (Test-Path $desktopLink) -or
            $shell.CreateShortcut($startLink).TargetPath -ine $target) {
            throw 'Fresh setup must create only the Start Menu shortcut.'
        }
        Remove-Item -LiteralPath $startLink
        Update-FocuserShortcuts $shell $programs $desktop $target $key '1'
        Update-FocuserShortcuts $shell $programs $desktop $target $key '1'
        if ((Test-Path $startLink) -or @(Get-ChildItem $desktop -Filter '*.lnk').Count -ne 1 -or
            $shell.CreateShortcut($desktopLink).TargetPath -ine $target) {
            throw 'Upgrade must honor a removed Start Menu shortcut and reuse the opted-in desktop shortcut.'
        }
        Update-FocuserShortcuts $shell $programs $desktop $target $key '0'
        if (Test-Path $desktopLink) { throw 'Clearing the desktop option must remove the Focuser shortcut.' }
        $otherLink = $shell.CreateShortcut($desktopLink)
        $otherLink.TargetPath = Join-Path $fixture 'another-app.exe'
        $otherLink.Save()
        Update-FocuserShortcuts $shell $programs $desktop $target $key 'remove'
        if (!(Test-Path $desktopLink) -or (Get-ItemProperty $key).StartMenuInitialized) {
            throw 'Uninstall must preserve other apps and reset the shortcut default for a fresh install.'
        }
    } finally {
        Remove-Item -LiteralPath $fixture, $key -Recurse -Force -ErrorAction SilentlyContinue
    }
}

# Exercise the production completion decisions without starting a resident.
$directory = [IO.Path]::GetTempPath()
$identityFile = 'build-identity.json'
$taskName = 'Focuser'
$events = [System.Collections.Generic.List[string]]::new()
function Get-Digest { 'installed-digest' }
function Get-BuildIdentity { 'identity' }
function Read-Entry { 'entry' }
function Assert-NativeEntry($Entry, $Identity) {
    if ($Entry -cne 'entry' -or $Identity -cne 'identity') { throw 'Unverified installation' }
    $events.Add('Verified')
}
function Get-NativeTask { @{ Enabled = $startupEnabled } }
function Invoke-SetupCheck([string] $Action) {
    if ($Action -cne '--native-setup-ready') { throw 'Expected the resident readiness check' }
    $residentReady
}
function Restore-Resident([bool] $ShouldRun) {
    if (!$ShouldRun) { throw 'Expected the normal protected start' }
    $events.Add('Resident')
}
function Invoke-SetupProbe([string] $Action, [string] $Mode, [int] $TimeoutMs) {
    if ($Action -cne '--native-setup-activate' -or $TimeoutMs -ne 25000) {
        throw 'Expected the bounded resident activation probe'
    }
    $events.Add($Mode)
    @{ Success = $launchSucceeds; Reason = 'test failure' }
}

$startupEnabled = $true
$launchSucceeds = $true
$residentReady = $true
Open-InstalledFocuser 'installed-digest'
if (($events -join ',') -cne 'Verified,resident') { throw 'Setup must activate a ready resident directly.' }
$events.Clear()
$residentReady = $false
Open-InstalledFocuser 'installed-digest'
if (($events -join ',') -cne 'Verified,Resident,resident') { throw 'Wrong protected launch order.' }
$events.Clear()
$startupEnabled = $false
Open-InstalledFocuser 'installed-digest'
if (($events -join ',') -cne 'Verified,desktop') { throw 'Launch changed the disabled startup preference.' }
$events.Clear()
try {
    Open-InstalledFocuser 'superseded-digest'
    throw 'Opening a superseded build should fail'
} catch {
    if ($_.Exception.Message -notlike '*build changed*' -or $events.Count) { throw }
}
$launchSucceeds = $false
try {
    Open-InstalledFocuser 'installed-digest'
    throw 'The wizard should be able to report a launch failure'
} catch {
    if ($_.Exception.Message -notlike '*could not activate its window*test failure*') { throw }
}

$wizard = Get-Content -Raw (Join-Path $PSScriptRoot 'native-test.nsi')
if ($wizard -notmatch '(?s)ReadRegStr[^\r\n]+"InstallLocation".+?"Install Focuser"' -or
    $wizard -notmatch '(?s)ReadRegStr[^\r\n]+"DisplayVersion".+?"Installed version:' -or
    $wizard -notmatch '(?s)ReadRegStr[^\r\n]+"SourceSHA".+?== "\$\{SOURCE_SHA\}".+?"Repair Focuser".+?"Upgrade Focuser"' -or
    $wizard -notmatch 'Incoming version: \$\{APP_VERSION\}') {
    throw 'The wizard must distinguish a fresh install, an exact-build repair, and an upgrade with version information.'
}
if ($wizard -notmatch '(?m)^!define MUI_FINISHPAGE_RUN\r?$' -or
    $wizard -notmatch '(?m)^!define MUI_FINISHPAGE_RUN_FUNCTION OpenFocuser\r?$' -or
    $wizard -match '(?m)^!define MUI_FINISHPAGE_RUN_NOTCHECKED\b' -or
    $wizard -notmatch '(?m)^ *StrCpy \$DesktopChoice \$\{BST_UNCHECKED\}\r?$') {
    throw 'Open Focuser must be opt-out and the desktop shortcut opt-in.'
}
$open = [regex]::Match($wizard, '(?ms)^Function OpenFocuser\r?\n(.*?)^FunctionEnd').Groups[1].Value
if ($open -notmatch 'nsExec::ExecToStack.*--native-setup-open' -or
    $open -notmatch 'MessageBox MB_ICONEXCLAMATION[^\r\n]+\$1' -or
    $open -match '\b(Abort|Quit|SetErrorLevel)\b') {
    throw 'A completion launch failure must leave the successful installation intact.'
}
Write-Output 'Native installer experience checks passed.'
