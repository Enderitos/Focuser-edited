param(
    [ValidateSet('Prepare', 'Retire', 'Register')] [string] $Operation,
    [Parameter(Mandatory)] [ValidateRange(1, 4294967295)] [uint32] $MaintenancePid,
    [switch] $NativeRecovery,
    [switch] $DefineOnly
)

$ErrorActionPreference = 'Stop'
$current = [Security.Principal.WindowsIdentity]::GetCurrent()
$sid = $current.User.Value
$trusted = @($sid, 'S-1-5-18', 'S-1-5-32-544')
$legacy = [IO.Path]::Combine([Environment]::GetFolderPath('LocalApplicationData'), 'Programs\Focuser\focuser-ui.exe')
$directory = [IO.Path]::Combine([Environment]::GetFolderPath('ProgramFiles'), 'Focuser Machine')
$installed = [IO.Path]::Combine($directory, 'focuser-ui.exe')
$taskName = 'Focuser'
$recoveryTaskName = 'Focuser Recovery'
$scheduler = [Activator]::CreateInstance([type]::GetTypeFromProgID('Schedule.Service'))
$scheduler.Connect()
$root = $scheduler.GetFolder('\')

function Find-FocuserTask([string] $Name = $taskName) {
    foreach ($entry in $root.GetTasks(1)) {
        if ($entry.Name -ieq $Name) { return $entry }
    }
}

function Resolve-AccountSid([string] $Account) {
    if ($Account -match '^S-1-') { return ([Security.Principal.SecurityIdentifier] $Account).Value }
    return ([Security.Principal.NTAccount] $Account).Translate([Security.Principal.SecurityIdentifier]).Value
}

function Get-VerifiedTask($Task, [switch] $Recovery) {
    $definition = $Task.Definition
    $owner = ([Security.AccessControl.RawSecurityDescriptor]::new($Task.GetSecurityDescriptor(1))).Owner.Value
    if ($owner -notin $trusted -or (Resolve-AccountSid $definition.Principal.UserId) -cne $sid -or
        $definition.Principal.LogonType -ne 3 -or $definition.Principal.RunLevel -ne 1 -or
        $definition.Triggers.Count -ne 1 -or
        $definition.Actions.Count -ne 1 -or $definition.Actions.Item(1).Type -ne 0) {
        throw 'An unrelated or unexpected Focuser task exists. No task was removed.'
    }
    $action = $definition.Actions.Item(1)
    $target = $action.Path.Trim('"')
    $trigger = $definition.Triggers.Item(1)
    if ($Recovery) {
        if ($target -ine $installed -or $action.Arguments -cne '--recovery-check' -or
            $action.WorkingDirectory -ine $directory -or
            ($trigger.Type -eq 9 -and (Resolve-AccountSid $trigger.UserId) -cne $sid)) {
            throw 'The existing Focuser recovery task action or trigger was not recognized.'
        }
        # Upgrades and uninstalls must also recognize the old logon-only task.
        Assert-RecoverySchedule $definition -ForRetirement
        return $target
    }
    if ($trigger.Type -ne 9) { throw 'The existing Focuser startup trigger was not recognized.' }
    $triggerUser = [string] $trigger.UserId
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

function Set-StartupSchedule($Definition, [string] $UserSid) {
    $Definition.Settings.MultipleInstances = 2 # TASK_INSTANCES_IGNORE_NEW
    $Definition.Settings.ExecutionTimeLimit = 'PT0S'
    Set-StartupBatterySettings $Definition.Settings
    $trigger = $Definition.Triggers.Create(9) # TASK_TRIGGER_LOGON
    $trigger.UserId = $UserSid
    $trigger.Enabled = $true
}

function Assert-StartupSchedule($Definition, [string] $UserSid) {
    $settings = $Definition.Settings
    if ($Definition.Triggers.Count -ne 1) { throw 'The startup task must have exactly one trigger.' }
    $trigger = $Definition.Triggers.Item(1)
    if ($trigger.Type -ne 9 -or !$trigger.Enabled -or
        (Resolve-AccountSid $trigger.UserId) -cne $UserSid -or $trigger.Repetition.Interval -or
        $settings.MultipleInstances -ne 2 -or $settings.ExecutionTimeLimit -cne 'PT0S') {
        throw 'The startup task did not retain its interactive logon schedule.'
    }
    Assert-StartupBatterySettings $settings
}

function Set-RecoverySchedule($Definition) {
    Set-StartupBatterySettings $Definition.Settings
    $Definition.Settings.MultipleInstances = 2 # TASK_INSTANCES_IGNORE_NEW
    $Definition.Settings.ExecutionTimeLimit = 'PT1M'
    $trigger = $Definition.Triggers.Create(1) # TASK_TRIGGER_TIME
    # An interactive principal can use the same minute cadence at installation
    # and after later sign-ins. A second trigger would create another cadence.
    $trigger.StartBoundary = [DateTimeOffset]::Now.AddSeconds(15).ToString(
        "yyyy-MM-dd'T'HH:mm:sszzz", [Globalization.CultureInfo]::InvariantCulture)
    $trigger.Repetition.Interval = 'PT1M' # Omit Duration for indefinite repetition.
}

function Assert-RecoverySchedule($Definition, [switch] $ForRetirement) {
    $settings = $Definition.Settings
    if ($Definition.Triggers.Count -ne 1) { throw 'The recovery task must have exactly one trigger.' }
    $trigger = $Definition.Triggers.Item(1)
    $legacyLogon = $ForRetirement -and $trigger.Type -eq 9
    if ((!$legacyLogon -and ($trigger.Type -ne 1 -or !$trigger.StartBoundary -or $trigger.EndBoundary)) -or
        (!$ForRetirement -and !$trigger.Enabled) -or $trigger.Repetition.Interval -cne 'PT1M' -or
        $trigger.Repetition.Duration -or
        $settings.RestartCount -ne 0 -or $settings.MultipleInstances -ne 2 -or
        $settings.ExecutionTimeLimit -cne 'PT1M') {
        throw 'The recovery task did not retain its one-minute check schedule.'
    }
    Assert-StartupBatterySettings $settings
}

function Assert-RecoveryActive($Task) {
    for ($attempt = 0; $attempt -lt 4; $attempt++) {
        $next = $Task.NextRunTime
        $now = Get-Date
        if ($Task.Enabled -and $null -ne $next -and [datetime] $next -gt $now -and
            [datetime] $next -le $now.AddSeconds(75)) { return }
        Start-Sleep -Milliseconds 250
    }
    throw "The recovery task has no imminent next run ($next)."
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

function Confirm-RegisteredTaskAcl($Task, [string] $Sddl) {
    $descriptor = $Task.GetSecurityDescriptor(5)
    try {
        Assert-ProtectedTaskAcl $Sddl $descriptor
    } catch {
        # Scheduler registration can normalize the ACL. Reapply and verify
        # while the task is disabled.
        $Task.SetSecurityDescriptor($Sddl, 16)
        $descriptor = $Task.GetSecurityDescriptor(5)
        Assert-ProtectedTaskAcl $Sddl $descriptor
    }
    return $descriptor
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

function Write-NativeHostManifests([string] $Destination = $directory) {
    $native = [IO.Path]::Combine($directory, 'focuser-native.exe')
    if (-not [IO.File]::Exists([IO.Path]::Combine($Destination, 'focuser-native.exe'))) { throw 'The Focuser native messaging host is missing.' }
    $destinationManifests = [IO.Path]::Combine($Destination, 'native-messaging')
    [void] [IO.Directory]::CreateDirectory($destinationManifests)
    $path = $native.Replace('\', '/')
    $manifest = '{"name":"com.focuser.native","description":"Focuser Native Messaging Host","path":"' +
        $path + '","type":"stdio",'
    [IO.File]::WriteAllText([IO.Path]::Combine($destinationManifests, 'com.focuser.native.json'),
        $manifest + '"allowed_origins":["chrome-extension://kdkmjbjegdcjdlbciifigfkifookbppg/"]}')
    [IO.File]::WriteAllText([IO.Path]::Combine($destinationManifests, 'com.focuser.native.firefox.json'),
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

function Suspend-FocuserTasks($Tasks, $Journal, [uint32] $MaintenancePid, [string] $Legacy, [string] $Installed) {
    foreach ($entry in $Tasks) { Assert-StartupTaskIdle $entry.Task }
    try {
        foreach ($entry in $Tasks) {
            $entry.WasEnabled = [bool] $entry.Task.Enabled
            $entry.Journaled = $null -eq $Journal.GetValue($entry.Preference, $null)
            if ($entry.Journaled) {
                $Journal.SetValue($entry.Preference, [int] $entry.WasEnabled, 'DWord')
            }
            $entry.Task.Enabled = $false
            if ((Get-VerifiedTask $entry.Task -Recovery:$entry.Recovery) -ine $entry.Target -or $entry.Task.Enabled) {
                throw 'A Focuser task changed during migration.'
            }
        }
        foreach ($entry in $Tasks) { Assert-StartupTaskIdle $entry.Task }
        Assert-NoRunningFocuser ([Diagnostics.Process]::GetProcessesByName('focuser-ui')) $MaintenancePid $Legacy $Installed
    } catch {
        foreach ($entry in $Tasks) {
            if ($entry.ContainsKey('WasEnabled') -and
                (Get-VerifiedTask $entry.Task -Recovery:$entry.Recovery) -ieq $entry.Target) {
                if ($entry.WasEnabled) { $entry.Task.Enabled = $true }
                if ($entry.Journaled) { $Journal.DeleteValue($entry.Preference, $false) }
            }
        }
        throw
    }
}

function Invoke-MachineStartup([switch] $PrepareDisabledTasks) {
# The restart preference survives an interrupted upgrade. This key lives in
# the installer-owned native HKLM view, not in the legacy profile.
$journalPath = 'SOFTWARE\FocuserMachine\Startup'
$hklm = [Microsoft.Win32.RegistryKey]::OpenBaseKey('LocalMachine', 'Registry64')
$journal = $hklm.CreateSubKey($journalPath)
try {
    $task = Find-FocuserTask
    $recovery = Find-FocuserTask $recoveryTaskName
    $recoveryPreference = "$sid.RecoveryEnabled"
    if ($Operation -ne 'Register') {
        Assert-NoRunningFocuser ([Diagnostics.Process]::GetProcessesByName('focuser-ui')) $MaintenancePid $legacy $installed
        if ($Operation -eq 'Prepare') { Set-MachineHostRegistrations Check }
        # Verify both tasks before changing either. Disable the checker first
        # so an upgrade or uninstall cannot race a newly scheduled check.
        $tasks = @()
        if ($null -ne $recovery) {
            $target = Get-VerifiedTask $recovery -Recovery
            $tasks += @{ Task = $recovery; Name = $recoveryTaskName; Target = $target; Recovery = $true; Preference = $recoveryPreference }
        }
        if ($null -ne $task) {
            $target = Get-VerifiedTask $task
            $tasks += @{ Task = $task; Name = $taskName; Target = $target; Recovery = $false; Preference = $sid }
        }
        Suspend-FocuserTasks $tasks $journal $MaintenancePid $legacy $installed
        foreach ($entry in $tasks) {
            $root.DeleteTask($entry.Name, 0)
            if ($null -ne (Find-FocuserTask $entry.Name)) { throw "Could not retire $($entry.Name)." }
        }
        $journal.DeleteValue('RecoveryStartupAcl', $false)
        $journal.DeleteValue('RecoveryCheckAcl', $false)
        $journal.DeleteValue('RecoveryPrincipal', $false)
        $journal.DeleteSubKey('RecoverySession', $false)
        [IO.File]::Delete([IO.Path]::Combine($directory, 'recovery.lock'))
        # An interrupted install can leave registrations even when no task
        # remains. Withdraw these before replacing any installed files.
        Set-MachineHostRegistrations Remove
    } elseif ($Operation -eq 'Register') {
        if ($null -ne $task -or $null -ne $recovery) { throw 'Refusing to overwrite an existing Focuser task.' }
        if (!$PrepareDisabledTasks -and -not [IO.File]::Exists($installed)) { throw 'Focuser has not been installed.' }

        Set-MachineHostRegistrations Check
        if (!$PrepareDisabledTasks) { Write-NativeHostManifests }
        $enableStartup = $journal.GetValue($sid, 1) -eq 1
        $enableRecovery = $journal.GetValue($recoveryPreference, 1) -eq 1
        # Task owner and writers are privileged. The interactive account may
        # read the task. CREATE | DONT_ADD_PRINCIPAL_ACE avoids overwriting.
        $sddl = "O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;$sid)"
        $created = @()
        try {
            $names = @($taskName)
            if ($NativeRecovery) { $names += $recoveryTaskName }
            foreach ($name in $names) {
                $isRecovery = $name -eq $recoveryTaskName
                $definition = $scheduler.NewTask(0)
                $definition.Principal.UserId = $sid
                $definition.Principal.LogonType = 3
                $definition.Principal.RunLevel = 1
                $definition.Settings.Enabled = $false
                if ($isRecovery) {
                    $definition.RegistrationInfo.Description = 'Checks whether the scheduled Focuser desktop needs crash recovery.'
                    Set-RecoverySchedule $definition
                } else {
                    $definition.RegistrationInfo.Description = 'Launches Focuser from its machine installation.'
                    Set-StartupSchedule $definition $sid
                }
                $action = $definition.Actions.Create(0)
                $action.Path = $installed
                $action.Arguments = if ($isRecovery) { '--recovery-check' } else { '--autostart' }
                $action.WorkingDirectory = $directory
                $registered = $root.RegisterTaskDefinition($name, $definition, 18, $sid, $null, 3, $sddl)
                $created += @{ Task = $registered; Name = $name; Recovery = $isRecovery }
                $null = Confirm-RegisteredTaskAcl $registered $sddl
                if ((Get-VerifiedTask $registered -Recovery:$isRecovery) -ine $installed -or $registered.Enabled) {
                    throw "The new $name task does not match its disabled machine definition."
                }
                if ($isRecovery) {
                    Assert-RecoverySchedule $registered.Definition
                } else {
                    Assert-StartupSchedule $registered.Definition $sid
                }
            }

            Set-MachineHostRegistrations Publish
            foreach ($entry in $created) {
                $enabled = !$PrepareDisabledTasks -and $(if ($entry.Recovery) { $enableRecovery } else { $enableStartup })
                if ($enabled) { $entry.Task.Enabled = $true }
                $descriptor = $entry.Task.GetSecurityDescriptor(5)
                Assert-ProtectedTaskAcl $sddl $descriptor
                if ([bool] $entry.Task.Enabled -ne $enabled) {
                    throw "The $($entry.Name) task did not retain its saved enabled state."
                }
                if ($entry.Recovery) {
                    Assert-RecoverySchedule $entry.Task.Definition
                    $journal.SetValue('RecoveryCheckAcl', $descriptor, 'String')
                    if ($enabled) { Assert-RecoveryActive ($root.GetTask($entry.Name)) }
                } else {
                    Assert-StartupSchedule $entry.Task.Definition $sid
                    if ($NativeRecovery) {
                        $journal.SetValue('RecoveryStartupAcl', $descriptor, 'String')
                        $journal.SetValue('RecoveryPrincipal', [string] $entry.Task.Definition.Principal.UserId, 'String')
                    }
                }
            }
            $journal.DeleteValue($sid, $false)
            if ($NativeRecovery) { $journal.DeleteValue($recoveryPreference, $false) }
        } catch {
            $failure = $_.Exception.Message
            foreach ($entry in $created) {
                try { $entry.Task.Enabled = $false } catch { $failure += " Could not disable $($entry.Name): $($_.Exception.Message)" }
            }
            foreach ($entry in $created) {
                try {
                    $root.DeleteTask($entry.Name, 0)
                    if ($null -ne (Find-FocuserTask $entry.Name)) { throw 'Task is still present.' }
                } catch { $failure += " Could not remove $($entry.Name): $($_.Exception.Message)" }
            }
            $journal.DeleteValue('RecoveryStartupAcl', $false)
            $journal.DeleteValue('RecoveryCheckAcl', $false)
            $journal.DeleteValue('RecoveryPrincipal', $false)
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
}

if (!$DefineOnly) { Invoke-MachineStartup }
