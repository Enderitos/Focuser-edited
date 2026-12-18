param(
    [ValidateSet('Prepare', 'Retire', 'Register')] [string] $Operation,
    [Parameter(Mandatory)] [ValidateRange(1, 4294967295)] [uint32] $MaintenancePid,
    [switch] $NativeRecovery
)

$ErrorActionPreference = 'Stop'
$current = [Security.Principal.WindowsIdentity]::GetCurrent()
$sid = $current.User.Value
$trusted = @($sid, 'S-1-5-18', 'S-1-5-32-544')
$legacy = [IO.Path]::Combine([Environment]::GetFolderPath('LocalApplicationData'), 'Programs\Focuser\focuser-ui.exe')
$directory = [IO.Path]::Combine([Environment]::GetFolderPath('ProgramFiles'), 'Focuser Machine')
$installed = [IO.Path]::Combine($directory, 'focuser-ui.exe')
$taskName = 'Focuser'
$scheduler = [Activator]::CreateInstance([type]::GetTypeFromProgID('Schedule.Service'))
$scheduler.Connect()
$root = $scheduler.GetFolder('\')

function Find-FocuserTask {
    foreach ($entry in $root.GetTasks(1)) {
        if ($entry.Name -ieq $taskName) { return $entry }
    }
}

function Resolve-AccountSid([string] $Account) {
    if ($Account -match '^S-1-') { return ([Security.Principal.SecurityIdentifier] $Account).Value }
    return ([Security.Principal.NTAccount] $Account).Translate([Security.Principal.SecurityIdentifier]).Value
}

function Get-VerifiedTask($Task) {
    $definition = $Task.Definition
    $owner = ([Security.AccessControl.RawSecurityDescriptor]::new($Task.GetSecurityDescriptor(1))).Owner.Value
    if ($owner -notin $trusted -or (Resolve-AccountSid $definition.Principal.UserId) -cne $sid -or
        $definition.Principal.LogonType -ne 3 -or $definition.Principal.RunLevel -ne 1 -or
        $definition.Triggers.Count -ne 1 -or $definition.Triggers.Item(1).Type -ne 9 -or
        $definition.Actions.Count -ne 1 -or $definition.Actions.Item(1).Type -ne 0) {
        throw 'An unrelated or unexpected Focuser task exists. No task was removed.'
    }
    $action = $definition.Actions.Item(1)
    $target = $action.Path.Trim('"')
    $triggerUser = [string] $definition.Triggers.Item(1).UserId
    if ($action.Arguments -cne '--autostart' -or
        ($target -ine $legacy -and $target -ine $installed) -or
        ($target -ieq $legacy -and ($action.WorkingDirectory -or
            ($triggerUser -and (Resolve-AccountSid $triggerUser) -cne $sid))) -or
        ($target -ieq $installed -and
            ($action.WorkingDirectory -ine $directory -or (Resolve-AccountSid $triggerUser) -cne $sid))) {
        throw 'The existing Focuser task action or trigger was not recognized.'
    }
    return $target
}

function Set-StartupBatterySettings($Settings) {
    $Settings.DisallowStartIfOnBatteries = $false
    $Settings.StopIfGoingOnBatteries = $false
}

function Assert-StartupBatterySettings($Settings) {
    if ($Settings.DisallowStartIfOnBatteries -ne $false -or
        $Settings.StopIfGoingOnBatteries -ne $false) {
        throw 'The startup task did not retain the requested battery settings.'
    }
}

function Set-StartupRecoverySettings($Settings) {
    $Settings.RestartInterval = 'PT1M'
    $Settings.RestartCount = 3
    # TASK_INSTANCES_IGNORE_NEW. Leave an already running desktop alone.
    $Settings.MultipleInstances = 2
}

function Assert-StartupRecoverySettings($Settings) {
    if ($Settings.RestartInterval -cne 'PT1M' -or $Settings.RestartCount -ne 3 -or
        $Settings.MultipleInstances -ne 2) {
        throw 'The startup task did not retain the requested recovery settings.'
    }
}

function Get-TaskGrantMasks($Descriptor) {
    $grants = @{}
    foreach ($ace in $Descriptor.DiscretionaryAcl) {
        if ($ace.AceType -ne 'AccessAllowed' -or $ace.AceFlags -ne 'None') {
            throw 'The startup ACL contains an unexpected access rule.'
        }
        $account = $ace.SecurityIdentifier.Value
        $grants[$account] = [int] $grants[$account] -bor $ace.AccessMask
    }
    return $grants
}

function Assert-ProtectedTaskAcl([string] $Requested, [string] $ReadBack) {
    $expected = [Security.AccessControl.RawSecurityDescriptor]::new($Requested)
    $actual = [Security.AccessControl.RawSecurityDescriptor]::new($ReadBack)
    $requiredFlags = [Security.AccessControl.ControlFlags] 'DiscretionaryAclPresent, DiscretionaryAclProtected'
    if ($actual.Owner -ne $expected.Owner -or $null -eq $actual.DiscretionaryAcl -or
        ($actual.ControlFlags -band $requiredFlags) -ne $requiredFlags) {
        throw 'The startup task has an unexpected owner or an unprotected DACL.'
    }

    # Explicit allow ACEs commute. Compare the SID and effective mask of each
    # grant independently of ACE order and the DACL auto-inheritance metadata.
    $expectedGrants = Get-TaskGrantMasks $expected
    $actualGrants = Get-TaskGrantMasks $actual
    if ($actualGrants.Count -ne $expectedGrants.Count) {
        throw 'The startup ACL grants access to an unexpected set of accounts.'
    }
    foreach ($account in $expectedGrants.Keys) {
        if ($actualGrants[$account] -ne $expectedGrants[$account]) {
            throw "The startup ACL has unexpected rights for $account."
        }
    }
}

$manifestDirectory = [IO.Path]::Combine($directory, 'native-messaging')
$chromeManifest = [IO.Path]::Combine($manifestDirectory, 'com.focuser.native.json')
$firefoxManifest = [IO.Path]::Combine($manifestDirectory, 'com.focuser.native.firefox.json')
$hostManifests = @{
    'Google\Chrome' = $chromeManifest
    'Microsoft\Edge' = $chromeManifest
    'BraveSoftware\Brave-Browser' = $chromeManifest
    'Mozilla' = $firefoxManifest
}

function Set-MachineHostRegistrations([string] $Mode) {
    $errors = @()
    foreach ($view in 'Registry64', 'Registry32') {
        $machineHive = [Microsoft.Win32.RegistryKey]::OpenBaseKey('LocalMachine', $view)
        try {
            foreach ($browser in $hostManifests.Keys) {
                $path = 'Software\' + $browser + '\NativeMessagingHosts\com.focuser.native'
                $manifest = $hostManifests[$browser]
                $key = $null
                try {
                    $key = $machineHive.OpenSubKey($path, $Mode -eq 'Remove')
                    $old = $null
                    if ($null -ne $key) {
                        $old = $key.GetValue('', $null, 'DoNotExpandEnvironmentNames')
                    }
                    if ($Mode -eq 'Remove') {
                        if ($old -is [string] -and $old -ieq $manifest) {
                            $key.DeleteValue('')
                            if ($key.ValueCount -eq 0 -and $key.SubKeyCount -eq 0) {
                                $key.Dispose()
                                $key = $null
                                $machineHive.DeleteSubKey($path, $false)
                            }
                        }
                        continue
                    }
                    if ($null -ne $old -and $old -ine $manifest) {
                        throw 'Another machine-wide Focuser native messaging host is registered.'
                    }
                    if ($Mode -eq 'Publish') {
                        if ($null -ne $key) { $key.Dispose() }
                        $key = $machineHive.CreateSubKey($path)
                        $key.SetValue('', $manifest, 'String')
                    }
                } catch {
                    $errors += "${view}:$path - $($_.Exception.Message)"
                } finally {
                    if ($null -ne $key) { $key.Dispose() }
                }
            }
        } finally { $machineHive.Dispose() }
    }
    if ($errors.Count) { throw ($errors -join [Environment]::NewLine) }
}

function Write-NativeHostManifests {
    $native = [IO.Path]::Combine($directory, 'focuser-native.exe')
    if (-not [IO.File]::Exists($native)) { throw 'The Focuser native messaging host is missing.' }
    [void] [IO.Directory]::CreateDirectory($manifestDirectory)
    $path = $native.Replace('\', '/')
    $manifest = '{"name":"com.focuser.native","description":"Focuser Native Messaging Host","path":"' +
        $path + '","type":"stdio",'
    [IO.File]::WriteAllText($chromeManifest,
        $manifest + '"allowed_origins":["chrome-extension://kdkmjbjegdcjdlbciifigfkifookbppg/"]}')
    [IO.File]::WriteAllText($firefoxManifest,
        $manifest + '"allowed_extensions":["focuser@focuser-app"]}')
}

function Assert-NoRunningFocuser($Processes, [uint32] $MaintenancePid, [string] $Legacy, [string] $Installed) {
    foreach ($process in $Processes) {
        try {
            # Retire runs from the installed executable. Exempt only the
            # Rust maintenance caller, whose PID it supplies directly.
            if ($process.Id -ne $MaintenancePid -and $process.MainModule.FileName -in $Legacy, $Installed) {
                throw 'Quit Focuser from its tray before retrying installation or uninstall.'
            }
        } finally { $process.Dispose() }
    }
}

function Assert-StartupTaskIdle($Task) {
    # A disabled task can still have a running instance. State alone is
    # insufficient after disabling it to prevent new launches and retries.
    if ($Task.State -in 2, 4 -or $Task.GetInstances(0).Count -ne 0) {
        throw 'Focuser startup is running or queued. Retry after Focuser has quit.'
    }
}

# The restart preference survives an interrupted upgrade. This key lives in
# the installer-owned native HKLM view, not in the legacy profile.
$journalPath = 'SOFTWARE\FocuserMachine\Startup'
$hklm = [Microsoft.Win32.RegistryKey]::OpenBaseKey('LocalMachine', 'Registry64')
$journal = $hklm.CreateSubKey($journalPath)
try {
    $task = Find-FocuserTask
    if ($Operation -ne 'Register') {
        Assert-NoRunningFocuser ([Diagnostics.Process]::GetProcessesByName('focuser-ui')) $MaintenancePid $legacy $installed
        if ($Operation -eq 'Prepare') { Set-MachineHostRegistrations Check }
        if ($null -ne $task) {
            $target = Get-VerifiedTask $task
            Assert-StartupTaskIdle $task
            $wasEnabled = [bool] $task.Enabled
            $recordedForThisAttempt = $null -eq $journal.GetValue($sid, $null)
            if ($recordedForThisAttempt) {
                $journal.SetValue($sid, [int] $wasEnabled, 'DWord')
            }
            $task.Enabled = $false
            if ((Get-VerifiedTask $task) -ine $target -or $task.Enabled) {
                throw 'The startup task changed during migration.'
            }
            try {
                Assert-StartupTaskIdle $task
                Assert-NoRunningFocuser ([Diagnostics.Process]::GetProcessesByName('focuser-ui')) $MaintenancePid $legacy $installed
            } catch {
                if ($wasEnabled) { $task.Enabled = $true }
                if ($recordedForThisAttempt) { $journal.DeleteValue($sid, $false) }
                throw
            }
            $root.DeleteTask($taskName, 0)
            if ($null -ne (Find-FocuserTask)) { throw 'Could not retire the Focuser task.' }
        }
        # An interrupted install can leave registrations even when no task
        # remains. Withdraw these before replacing any installed files.
        Set-MachineHostRegistrations Remove
    } elseif ($Operation -eq 'Register') {
        if ($null -ne $task) { throw 'Refusing to overwrite an existing Focuser task.' }
        if (-not [IO.File]::Exists($installed)) { throw 'Focuser has not been installed.' }

        Set-MachineHostRegistrations Check
        Write-NativeHostManifests

        $definition = $scheduler.NewTask(0)
        $definition.RegistrationInfo.Description = 'Launches Focuser from its machine installation.'
        $definition.Principal.UserId = $sid
        $definition.Principal.LogonType = 3
        $definition.Principal.RunLevel = 1
        $enableStartup = $journal.GetValue($sid, 1) -eq 1
        $definition.Settings.Enabled = $false
        $definition.Settings.ExecutionTimeLimit = 'PT0S'
        Set-StartupBatterySettings $definition.Settings
        if ($NativeRecovery) { Set-StartupRecoverySettings $definition.Settings }
        $trigger = $definition.Triggers.Create(9)
        $trigger.UserId = $sid
        $action = $definition.Actions.Create(0)
        $action.Path = $installed
        $action.Arguments = '--autostart'
        $action.WorkingDirectory = $directory
        # Task owner and writers are privileged. The interactive account may
        # read the task. The scheduler triggers it at that account's logon.
        $sddl = "O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;$sid)"
        # CREATE | DONT_ADD_PRINCIPAL_ACE. Never overwrite a task in a race.
        $registered = $root.RegisterTaskDefinition($taskName, $definition, 18, $sid, $null, 3, $sddl)
        try {
            $initial = $registered.GetSecurityDescriptor(5)
            $sections = [Security.AccessControl.AccessControlSections] 'Owner, Access'
            $expected = ([Security.AccessControl.RawSecurityDescriptor]::new($sddl)).GetSddlForm($sections)
            try {
                Assert-ProtectedTaskAcl $sddl $initial
            } catch {
                # Reapply the descriptor to the registered object if creation
                # applied different security. The task is still disabled.
                $actual = $initial
                try {
                    $registered.SetSecurityDescriptor($sddl, 16)
                    $actual = $registered.GetSecurityDescriptor(5)
                    Assert-ProtectedTaskAcl $sddl $actual
                } catch {
                    throw "Startup ACL verification failed. Requested: $sddl; registered: $initial; after ACL update: $actual. $($_.Exception.Message)"
                }
            }
            if ($initial -cne $expected) {
                [Console]::WriteLine("Startup ACL requested: $expected; initially returned: $initial")
            }
            if ((Get-VerifiedTask $registered) -ine $installed -or $registered.Enabled) {
                throw 'The new startup task does not match its disabled machine definition.'
            }
            Assert-StartupBatterySettings $registered.Definition.Settings
            if ($NativeRecovery) { Assert-StartupRecoverySettings $registered.Definition.Settings }
            Set-MachineHostRegistrations Publish
            if ($enableStartup) { $registered.Enabled = $true }
            Assert-ProtectedTaskAcl $sddl ($registered.GetSecurityDescriptor(5))
            if ([bool] $registered.Enabled -ne $enableStartup) {
                throw 'The startup task did not retain the saved enabled state.'
            }
            Assert-StartupBatterySettings $registered.Definition.Settings
            if ($NativeRecovery) { Assert-StartupRecoverySettings $registered.Definition.Settings }
            $journal.DeleteValue($sid, $false)
        } catch {
            $failure = $_.Exception.Message
            try { $registered.Enabled = $false } catch { $failure += " Could not disable failed task: $($_.Exception.Message)" }
            try {
                $root.DeleteTask($taskName, 0)
                if ($null -ne (Find-FocuserTask)) { throw 'Task is still present.' }
            } catch { $failure += " Could not remove failed task: $($_.Exception.Message)" }
            try { Set-MachineHostRegistrations Remove } catch { $failure += " Could not withdraw native hosts: $($_.Exception.Message)" }
            throw $failure
        }
    }
    if ($Operation -ne 'Register') {
        $hku = [Microsoft.Win32.Registry]::CurrentUser
        $run = $hku.OpenSubKey('Software\Microsoft\Windows\CurrentVersion\Run', $true)
        if ($null -ne $run) {
            try {
                $old = $run.GetValue('Focuser', $null, 'DoNotExpandEnvironmentNames')
                if ($old -ieq ('"' + $legacy + '" --autostart') -or $old -ieq ($legacy + ' --autostart')) {
                    $run.DeleteValue('Focuser', $false)
                }
            } finally { $run.Dispose() }
        }
        $legacyManifestDirectory = [IO.Path]::Combine([Environment]::GetFolderPath('LocalApplicationData'), 'Focuser\native-messaging')
        foreach ($view in 'Registry64', 'Registry32') {
            $userHive = [Microsoft.Win32.RegistryKey]::OpenBaseKey('CurrentUser', $view)
            try {
                foreach ($browser in 'Google\Chrome', 'Microsoft\Edge', 'BraveSoftware\Brave-Browser', 'Mozilla') {
                    $path = 'Software\' + $browser + '\NativeMessagingHosts\com.focuser.native'
                    $key = $userHive.OpenSubKey($path, $true)
                    if ($null -eq $key) { continue }
                    try {
                        $manifest = if ($browser -eq 'Mozilla') { 'com.focuser.native.firefox.json' } else { 'com.focuser.native.json' }
                        if ($key.GetValue('', $null, 'DoNotExpandEnvironmentNames') -ieq [IO.Path]::Combine($legacyManifestDirectory, $manifest)) {
                            $key.DeleteValue('', $false)
                        }
                    } finally { $key.Dispose() }
                }
            } finally { $userHive.Dispose() }
        }
    }
} finally {
    $journal.Dispose()
    $hklm.Dispose()
}
