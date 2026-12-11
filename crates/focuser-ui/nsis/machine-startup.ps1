param([ValidateSet('Retire', 'Register')] [string] $Operation)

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

# The restart preference survives an interrupted upgrade. This key lives in
# the installer-owned native HKLM view, not in the legacy profile.
$journalPath = 'SOFTWARE\FocuserMachine\Startup'
$hklm = [Microsoft.Win32.RegistryKey]::OpenBaseKey('LocalMachine', 'Registry64')
$journal = $hklm.CreateSubKey($journalPath)
try {
    $task = Find-FocuserTask
    if ($Operation -eq 'Retire') {
        foreach ($process in [Diagnostics.Process]::GetProcessesByName('focuser-ui')) {
            try {
                if ($process.MainModule.FileName -in $legacy, $installed) {
                    throw 'Quit Focuser from its tray before retrying installation or uninstall.'
                }
            } finally { $process.Dispose() }
        }
    }
    if ($Operation -eq 'Retire' -and $null -ne $task) {
        $target = Get-VerifiedTask $task
        if ($task.State -in 2, 4) { throw 'Focuser startup is running or queued. Retry after Focuser has quit.' }
        if ($null -eq $journal.GetValue($sid, $null)) {
            $journal.SetValue($sid, [int] $task.Enabled, 'DWord')
        }
        $task.Enabled = $false
        if ((Get-VerifiedTask $task) -ine $target -or $task.Enabled -or $task.State -in 2, 4) {
            throw 'The startup task changed during migration.'
        }
        $root.DeleteTask($taskName, 0)
        if ($null -ne (Find-FocuserTask)) { throw 'Could not retire the Focuser task.' }
    } elseif ($Operation -eq 'Register') {
        if ($null -ne $task) { throw 'Refusing to overwrite an existing Focuser task.' }
        if (-not [IO.File]::Exists($installed)) { throw 'Focuser has not been installed.' }

        $definition = $scheduler.NewTask(0)
        $definition.RegistrationInfo.Description = 'Launches Focuser from its machine installation.'
        $definition.Principal.UserId = $sid
        $definition.Principal.LogonType = 3
        $definition.Principal.RunLevel = 1
        $definition.Settings.Enabled = $journal.GetValue($sid, 1) -eq 1
        $definition.Settings.ExecutionTimeLimit = 'PT0S'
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
        $sections = [Security.AccessControl.AccessControlSections] 'Owner, Access'
        $expected = ([Security.AccessControl.RawSecurityDescriptor]::new($sddl)).GetSddlForm($sections)
        $actual = ([Security.AccessControl.RawSecurityDescriptor]::new($registered.GetSecurityDescriptor(5))).GetSddlForm($sections)
        if ($actual -cne $expected) {
            $registered.Enabled = $false
            $root.DeleteTask($taskName, 0)
            throw 'Task Scheduler did not preserve the requested protected startup ACL.'
        }
        $journal.DeleteValue($sid, $false)
    }
    if ($Operation -eq 'Retire') {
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
