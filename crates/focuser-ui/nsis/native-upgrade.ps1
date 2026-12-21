# Loaded as fixed source by the native NSIS maintenance entry point. All
# installation state lives in the 64-bit machine registry or Program Files.
$uninstallKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\FocuserNativePrototype'
$uninstallName = 'Focuser'
$legacyUninstallName = 'Focuser Machine (Native Prototype)'
$identityFile = 'build-identity.json'
$instanceFile = 'install-instance'
$binaries = @('focuser-ui.exe', 'focuser-native.exe', 'focuser-cli.exe')
$payloadFiles = $binaries + @('uninstall.exe', $identityFile, $instanceFile)
$registeredValues = @('DisplayName', 'DisplayIcon', 'UninstallString', 'InstallLocation', 'NoModify', 'NoRepair',
    'DisplayVersion', 'SourceSHA', 'OwnerSid')
$setupOwners = @('S-1-5-18', 'S-1-5-32-544', 'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464')
$nativeSddl = "O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;$sid)"

function Get-SafeItem([string] $Path, [int] $Mask = 0x500D0156) {
    try { $item = Get-Item -LiteralPath $Path -Force } catch [System.Management.Automation.ItemNotFoundException] { return }
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Reparse point: $Path" }
    $acl = $item.GetAccessControl()
    $sidType = [Security.Principal.SecurityIdentifier]
    if ($acl.GetOwner($sidType).Value -notin $setupOwners) { throw "Unsafe owner: $Path" }
    foreach ($rule in $acl.GetAccessRules($true, $true, $sidType)) {
        if ($rule.AccessControlType -eq 'Allow' -and !($rule.PropagationFlags -band 2) -and
            ($rule.FileSystemRights -band $Mask) -and $rule.IdentityReference.Value -notin $setupOwners) {
            throw "Unsafe write ACL: $Path"
        }
    }
    return $item
}

function Get-ProtectedFile([string] $Path) {
    $item = Get-SafeItem $Path
    if ($item -isnot [IO.FileInfo]) { throw "Expected a protected file at $Path" }
    return $item
}

function Get-ProtectedDirectory([string] $Path) {
    $item = Get-SafeItem $Path
    if ($item -isnot [IO.DirectoryInfo]) { throw "Expected a protected directory at $Path" }
    return $item
}

function Get-Digest([string] $Path) {
    $file = Get-ProtectedFile $Path
    (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Get-BuildIdentity([string] $Path) {
    $file = Get-ProtectedFile $Path
    $identity = [IO.File]::ReadAllText($file.FullName) | ConvertFrom-Json
    if ($identity.applicationVersion -cnotmatch '\A[0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.+-]+)?\z' -or
        $identity.sourceSha -cnotmatch '\A[0-9a-f]{40}\z' -or
        @($identity.binaries.PSObject.Properties).Count -ne $binaries.Count) {
        throw 'Invalid native build identity.'
    }
    foreach ($name in $binaries) {
        if ($identity.binaries.$name -cnotmatch '\A[0-9a-f]{64}\z' -or
            (Get-Digest ([IO.Path]::Combine($file.DirectoryName, $name))) -cne $identity.binaries.$name) {
            throw "Native build checksum mismatch: $name"
        }
    }
    return $identity
}

function Get-Inventory([string] $Path, [switch] $Baseline) {
    $folder = Get-ProtectedDirectory $Path
    $allowed = $payloadFiles + @('recovery.lock', 'native-messaging')
    foreach ($item in $folder.GetFileSystemInfos()) {
        if ($item.Name -cnotin $allowed) { throw "Unknown native installation item: $($item.FullName)" }
        $safe = Get-SafeItem $item.FullName
        if (($safe -is [IO.DirectoryInfo]) -ne ($item.Name -ceq 'native-messaging')) {
            throw "Unexpected native installation item type: $($item.FullName)"
        }
    }
    $required = $payloadFiles
    if ($Baseline) { $required = $binaries + 'uninstall.exe' }
    $inventory = [ordered]@{}
    foreach ($name in $required) { $inventory[$name] = Get-Digest ([IO.Path]::Combine($Path, $name)) }
    if (!$Baseline -and [IO.File]::ReadAllText([IO.Path]::Combine($Path, $instanceFile)) -cnotmatch '\A[0-9a-f]{32}\z') {
        throw 'Invalid native installation transaction marker.'
    }
    $manifests = Get-ProtectedDirectory ([IO.Path]::Combine($Path, 'native-messaging'))
    $manifestNames = @('com.focuser.native.json', 'com.focuser.native.firefox.json')
    if (@($manifests.GetFileSystemInfos()).Count -ne $manifestNames.Count) { throw 'Unknown native messaging layout.' }
    foreach ($name in $manifestNames) {
        $file = [IO.Path]::Combine('native-messaging', $name)
        $inventory[$file] = Get-Digest ([IO.Path]::Combine($Path, $file))
        $manifest = [IO.File]::ReadAllText([IO.Path]::Combine($Path, $file)) | ConvertFrom-Json
        if ($manifest.name -cne 'com.focuser.native' -or $manifest.type -cne 'stdio' -or
            ([string] $manifest.path).Replace('/', [IO.Path]::DirectorySeparatorChar) -ine [IO.Path]::Combine($directory, 'focuser-native.exe')) {
            throw "Unrecognized Focuser native messaging manifest: $file"
        }
        if ($name -ceq $manifestNames[0]) {
            if (@($manifest.allowed_origins).Count -ne 1 -or
                $manifest.allowed_origins[0] -cne 'chrome-extension://kdkmjbjegdcjdlbciifigfkifookbppg/' -or
                $null -ne $manifest.allowed_extensions) { throw 'Unrecognized Chrome native messaging origin.' }
        } elseif (@($manifest.allowed_extensions).Count -ne 1 -or
            $manifest.allowed_extensions[0] -cne 'focuser@focuser-app' -or $null -ne $manifest.allowed_origins) {
            throw 'Unrecognized Firefox native messaging extension.'
        }
    }
    return $inventory
}

function Assert-Inventory([string] $Path, $Expected, [switch] $Baseline) {
    $actual = Get-Inventory $Path -Baseline:$Baseline
    foreach ($entry in $Expected.PSObject.Properties) {
        if ($actual[$entry.Name] -cne $entry.Value) { throw "Verification failed for $Path\$($entry.Name)" }
    }
    if ($actual.Count -ne @($Expected.PSObject.Properties).Count) { throw "Unexpected inventory for $Path" }
}

function Read-Entry {
    $key = $machineRegistry.OpenSubKey($uninstallKey)
    if ($null -eq $key) { return }
    try {
        $values = [ordered]@{}
        if ($key.SubKeyCount) { throw 'Unexpected contents in the native uninstall entry.' }
        foreach ($name in $key.GetValueNames()) {
            if ($name -cnotin $registeredValues) { throw "Unexpected native uninstall value: $name" }
            $kind = if ($name -in 'NoModify', 'NoRepair') { 'DWord' } else { 'String' }
            if ($key.GetValueKind($name) -ne $kind) { throw "Unexpected registry type: $name" }
            $values[$name] = $key.GetValue($name)
        }
        [pscustomobject] $values
    } finally { $key.Dispose() }
}

function Write-Entry($Values) {
    $null = Read-Entry
    if ($null -eq $Values) {
        $machineRegistry.DeleteSubKey($uninstallKey, $false)
        $machineRegistry.Flush()
        return
    }
    $key = $machineRegistry.CreateSubKey($uninstallKey)
    try {
        foreach ($name in $registeredValues) {
            if ($null -eq $Values.PSObject.Properties[$name]) {
                $key.DeleteValue($name, $false)
            } else {
                $kind = if ($name -in 'NoModify', 'NoRepair') { 'DWord' } else { 'String' }
                $key.SetValue($name, $Values.$name, $kind)
            }
        }
        $key.Flush()
    } finally { $key.Dispose() }
}

function Assert-Entry($Expected) {
    $actual = Read-Entry
    if ($null -eq $Expected -and $null -eq $actual) { return }
    if ($null -eq $actual -or $null -eq $Expected -or
        @($actual.PSObject.Properties).Count -ne @($Expected.PSObject.Properties).Count) {
        throw 'The Apps & Features entry does not match the transaction.'
    }
    foreach ($value in $Expected.PSObject.Properties) {
        if ($actual.($value.Name) -cne $value.Value) { throw "Uninstall entry verification failed: $($value.Name)" }
    }
}

function Assert-NativeEntry($Entry, $Identity) {
    if ($null -eq $Entry -or $Entry.DisplayName -cnotin $uninstallName, $legacyUninstallName -or
        $Entry.InstallLocation -ine $directory -or $Entry.UninstallString -ine ('"' + $directory + '\uninstall.exe"') -or
        $Entry.NoModify -ne 1 -or $Entry.NoRepair -ne 1) {
        throw 'The Apps & Features entry does not identify the expected native Focuser installation.'
    }
    if ($null -eq $Identity) {
        if (@($Entry.PSObject.Properties).Count -ne 5) { throw 'Incomplete native build identity.' }
    } elseif ($Entry.OwnerSid -cne $sid -or $Entry.DisplayVersion -cne $Identity.applicationVersion -or
        $Entry.SourceSHA -cne $Identity.sourceSha) {
        throw 'The installed build identity or installation account does not match.'
    }
    if ($null -ne $Entry.PSObject.Properties['DisplayIcon'] -and $Entry.DisplayIcon -ine ('"' + $installed + '",0')) {
        throw 'The Apps & Features icon does not identify the protected Focuser executable.'
    }
}

function New-NativeEntry($Identity) {
    [pscustomobject] @{
        DisplayName = $uninstallName; InstallLocation = $directory
        DisplayIcon = '"' + $installed + '",0'
        UninstallString = '"' + $directory + '\uninstall.exe"'; NoModify = 1; NoRepair = 1
        DisplayVersion = $Identity.applicationVersion; SourceSHA = $Identity.sourceSha; OwnerSid = $sid
    }
}

function Get-NativeTask([string] $Name) {
    $task = Find-FocuserTask $Name
    if ($null -ne $task) {
        if ((Get-VerifiedTask $task -Recovery:($Name -eq $recoveryTaskName)) -ine $installed) {
            throw "The $Name task does not target the native machine installation."
        }
        Assert-ProtectedTaskAcl $nativeSddl ($task.GetSecurityDescriptor(5))
        Assert-StartupBatterySettings $task.Definition.Settings
        return $task
    }
}

function Get-TaskDefinition($Task) {
    # Enabled is journaled separately and deliberately changes during setup.
    $xml = [xml] $Task.Xml
    $ns = [Xml.XmlNamespaceManager]::new($xml.NameTable)
    $ns.AddNamespace('t', 'http://schemas.microsoft.com/windows/2004/02/mit/task')
    $enabled = $xml.SelectSingleNode('/t:Task/t:Settings/t:Enabled', $ns)
    if ($null -ne $enabled) { [void] $enabled.ParentNode.RemoveChild($enabled) }
    return $xml.OuterXml
}

function Get-VerifiedTransactionTask($Saved) {
    $task = Get-NativeTask $Saved.Name
    if ($null -eq $task -or (Get-TaskDefinition $task) -cne $Saved.Definition) {
        throw "The $($Saved.Name) task definition changed during setup."
    }
    return $task
}

function Wait-Bounded([int] $Seconds, [scriptblock] $Ready, [string] $Failure) {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        if (& $Ready) { return }
        Start-Sleep -Milliseconds 300
    } while ($timer.Elapsed.TotalSeconds -lt $Seconds)
    throw $Failure
}

function Assert-TasksQuiesced($Tasks) {
    foreach ($saved in $Tasks) {
        $task = Get-VerifiedTransactionTask $saved
        if ($task.Enabled) { throw "The $($saved.Name) task is enabled." }
        Assert-StartupTaskIdle $task
    }
}

function Suspend-NativeTasks($Tasks) {
    # Array is ordered recovery, startup. Wait for a recovery invocation
    # to leave before disabling startup. Allow the scheduler to report the
    # just-closed startup instance as idle before proceeding.
    foreach ($saved in $Tasks) {
        $task = Get-VerifiedTransactionTask $saved
        $task.Enabled = $false
        $task = Get-VerifiedTransactionTask $saved
        if ($task.Enabled) { throw "Could not disable $($saved.Name)." }
        $description = if ($saved.Name -eq $recoveryTaskName) { 'recovery' } else { 'startup' }
        Wait-Bounded 15 {
            $check = Get-VerifiedTransactionTask $saved
            !$check.Enabled -and $check.State -notin 2, 4 -and $check.GetInstances(0).Count -eq 0
        } "The $description task is still queued or running. Retry once it has finished."
    }
}

function Restore-TaskStates($Tasks) {
    # Restore startup before recovery. Both definitions must still match.
    foreach ($saved in $Tasks | Sort-Object { $_.Name -eq $recoveryTaskName }) {
        $task = Get-VerifiedTransactionTask $saved
        if ([bool] $task.Enabled -ne [bool] $saved.Enabled) { $task.Enabled = $saved.Enabled }
        if ([bool] (Get-VerifiedTransactionTask $saved).Enabled -ne [bool] $saved.Enabled) {
            throw "Could not verify the restored $($saved.Name) preference."
        }
    }
}

function Get-NativeProcesses {
    $filter = "Name='focuser-ui.exe' OR Name='focuser-native.exe' OR Name='focuser-cli.exe' OR Name='uninstall.exe' OR Name='Au_.exe'"
    foreach ($process in Get-CimInstance -ClassName Win32_Process -Filter $filter -OperationTimeoutSec 5) {
        if ($process.ProcessId -eq $nsisPid) { continue }
        if (!$process.ExecutablePath) {
            if (Get-Process -Id $process.ProcessId -ErrorAction SilentlyContinue) {
                throw "Cannot verify the image of $($process.Name) (PID $($process.ProcessId))."
            }
            continue
        }
        if ($process.ExecutablePath.StartsWith($directory + '\', [StringComparison]::OrdinalIgnoreCase) -or
            $process.ExecutablePath.StartsWith($previous + '\', [StringComparison]::OrdinalIgnoreCase) -or
            $process.ExecutablePath -ieq $legacy -or
            ($process.Name -ieq 'Au_.exe' -and $process.CommandLine -ilike "*_?=$directory*")) {
            $process
        }
    }
}

function Open-UpgradeAuthorizationKey {
    $key = $machineRegistry.OpenSubKey('SOFTWARE\FocuserMachine\Startup', $true)
    if ($null -eq $key) { throw 'Missing protected startup configuration.' }
    try {
        $acl = $key.GetAccessControl()
        $sidType = [Security.Principal.SecurityIdentifier]
        if ($acl.GetOwner($sidType).Value -notin $setupOwners) { throw 'Unsafe startup registry owner.' }
        foreach ($rule in $acl.GetAccessRules($true, $true, $sidType)) {
            if ($rule.AccessControlType -eq 'Allow' -and !($rule.PropagationFlags -band 2) -and
                ($rule.RegistryRights -band 0x500D0026) -and $rule.IdentityReference.Value -notin $setupOwners) {
                throw 'Unsafe startup registry write permissions.'
            }
        }
        return $key
    } catch { $key.Dispose(); throw }
}

function Invoke-SetupProbe([string] $Action, [string] $Argument, [int] $TimeoutMs = 6000, $Upgrade = $null) {
    $start = [Diagnostics.ProcessStartInfo]::new($bootstrap)
    $start.Arguments = if ($Argument) { "$Action $Argument" } else { $Action }
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardError = $true
    $start.StandardErrorEncoding = [Text.Encoding]::UTF8
    $start.RedirectStandardInput = $Action -cin '--native-setup-shutdown', '--native-setup-upgrade-shutdown'
    $authorization = $null
    $process = $null
    try {
        if ($Upgrade) { $authorization = Open-UpgradeAuthorizationKey }
        $process = [Diagnostics.Process]::Start($start)
        $diagnostic = $process.StandardError.ReadToEndAsync()
        if ($authorization) {
            # The operation lock serializes ticket issue and withdrawal. The
            # resident also verifies the pipe peer, its process creation time,
            # and both installation markers before accepting the ticket.
            $created = $process.StartTime.ToFileTimeUtc()
            $coordinator = [Diagnostics.Process]::GetCurrentProcess()
            try {
                $ticket = '{0}:{1}:{2}:{3}:{4}|{5}:{6}' -f $Upgrade.Id, $process.Id, $created,
                    $Upgrade.ResidentPid, $Upgrade.PriorInstance, $PID, $coordinator.StartTime.ToFileTimeUtc()
            } finally { $coordinator.Dispose() }
            $authorization.SetValue('UpgradeAuthorization', $ticket, 'String')
            $process.StandardInput.BaseStream.WriteByte(10)
            $process.StandardInput.BaseStream.Flush()
        }
        if (!$process.WaitForExit($TimeoutMs)) { throw "Focuser did not finish the $Action check. Close any open Focuser menus or dialogs and retry setup." }
        return @{ Success = $process.ExitCode -eq 0; Reason = $diagnostic.GetAwaiter().GetResult().Trim() }
    } finally {
        try {
            if ($process) {
                if ($start.RedirectStandardInput) { $process.StandardInput.Close() }
                $process.Dispose()
            }
        } finally {
            if ($authorization) {
                try { $authorization.DeleteValue('UpgradeAuthorization', $false) }
                finally { $authorization.Dispose() }
            }
        }
    }
}

function Invoke-SetupCheck([string] $Action, [string] $Argument) {
    (Invoke-SetupProbe $Action $Argument).Success
}

function Restore-Resident([bool] $ShouldRun, [string] $UpgradeId, $Trial) {
    if (!$ShouldRun) { return }
    $process = $null
    if (!(Invoke-SetupCheck '--native-setup-ready')) {
        $exited = if ($UpgradeId) { Invoke-SetupCheck '--native-setup-upgrade-exit' $UpgradeId }
            else { Invoke-SetupCheck '--native-setup-authorized-exit' }
        if ($exited) {
            Wait-Bounded 15 {
                (Invoke-SetupCheck '--native-setup-ready') -or
                    @(Get-NativeProcesses | Where-Object ExecutablePath -ieq $installed).Count -eq 0
            } 'The outgoing Focuser process is still closing. Retry setup after it exits.'
        }
        $processes = @(Get-NativeProcesses | Where-Object ExecutablePath -ieq $installed)
        if (!$processes.Count) {
            # Same verified interactive account. The previous resident was
            # enrolled and elevated, or this is the normal first clean start.
            $launchArgs = @('--recovery-consent')
            if ($UpgradeId) { $launchArgs += '--autostart' }
            $process = Start-Process -FilePath $installed -ArgumentList $launchArgs -WorkingDirectory $directory -PassThru
            if ($Trial) {
                $Trial.Process = $process
                # Retain the process handle through any rollback.
                $null = $process.Handle
            }
        }
        try {
            Wait-Bounded 20 {
                if ($process -and $process.HasExited) { throw 'The replacement Focuser resident exited before becoming ready.' }
                Invoke-SetupCheck '--native-setup-ready' $(if ($process) { $process.Id })
            } 'The protected Focuser resident did not become ready.'
        } finally {
            if ($process -and !$Trial) { $process.Dispose() }
        }
    }
}

function Save-SetupJournal($Record) {
    $bytes = [Text.Encoding]::UTF8.GetBytes(($Record | ConvertTo-Json -Depth 10 -Compress))
    $draft = "$journalFile.new"
    if (Get-SafeItem $draft) { [IO.File]::Delete($draft) }
    $stream = [IO.File]::Open($draft, 'CreateNew', 'Write', 'None')
    try {
        $stream.Write($bytes, 0, $bytes.Length)
        $stream.Flush($true)
    } finally { $stream.Dispose() }
    # Windows PowerShell binds $null to an empty path for a string parameter.
    if (Get-SafeItem $journalFile) { [IO.File]::Replace($draft, $journalFile, [NullString]::Value) }
    else { [IO.File]::Move($draft, $journalFile) }
}

function Remove-SetupTree([string] $Path) {
    $item = Get-SafeItem $Path
    if ($null -eq $item) { return }
    if ($item -isnot [IO.DirectoryInfo]) { throw "Expected a setup directory at $Path." }
    foreach ($child in $item.GetFileSystemInfos()) {
        $safe = Get-SafeItem $child.FullName
        if ($safe -is [IO.DirectoryInfo]) { Remove-SetupTree $safe.FullName }
        else { [IO.File]::Delete($safe.FullName) }
    }
    [IO.Directory]::Delete($item.FullName)
}

function Remove-CleanTasks {
    foreach ($name in $recoveryTaskName, $taskName) {
        $task = Get-NativeTask $name
        if ($null -eq $task) { continue }
        $task.Enabled = $false
        $task = Get-NativeTask $name
        if ($task.Enabled) { throw "Could not disable $name." }
        Assert-StartupTaskIdle $task
        $root.DeleteTask($name, 0)
        if ($null -ne (Find-FocuserTask $name)) { throw "Could not retire $name." }
    }
    $key = $machineRegistry.OpenSubKey('SOFTWARE\FocuserMachine\Startup', $true)
    if ($null -ne $key) {
        try {
            foreach ($name in 'RecoveryStartupAcl', 'RecoveryCheckAcl', 'RecoveryPrincipal', 'UpgradeAuthorization') {
                $key.DeleteValue($name, $false)
            }
            $key.DeleteSubKey('RecoverySession', $false)
            $key.Flush()
        } finally { $key.Dispose() }
    }
}

function Assert-RegisteredHosts {
    foreach ($view in 'Registry64', 'Registry32') {
        $hive = [Microsoft.Win32.RegistryKey]::OpenBaseKey('LocalMachine', $view)
        try {
            foreach ($browser in $hostManifests.Keys) {
                $key = $hive.OpenSubKey("Software\$browser\NativeMessagingHosts\com.focuser.native")
                if ($null -eq $key) { throw "Missing $browser native host ($view)." }
                try {
                    if ($key.GetValue('') -ine $hostManifests[$browser] -or $key.GetValueKind('') -ne 'String') {
                        throw "Unexpected $browser native host ($view)."
                    }
                } finally { $key.Dispose() }
            }
        } finally { $hive.Dispose() }
    }
}

function Get-SetupDisposition($Record) {
    if ($Record.Operation -eq 'Uninstall') {
        if ($Record.UninstallCommitted) { return 'Committed' }
        return 'Rollback'
    }
    if ($Record.Schema -eq 2 -and $Record.InstallCommitted) { return 'Committed' }
    if (Get-SafeItem $directory) {
        $marker = Get-SafeItem ([IO.Path]::Combine($directory, $instanceFile))
        if ($marker -is [IO.FileInfo] -and [IO.File]::ReadAllText($marker.FullName) -ceq $Record.Id) {
            if ($Record.Schema -eq 2) { return 'Published' }
            return 'Committed'
        }
    }
    return 'Rollback'
}

function Complete-Setup($Record, $Trial) {
    if ($Record.Operation -eq 'Uninstall') {
        if (Get-SafeItem $directory) { throw 'The retired installation path is still occupied.' }
        Remove-CleanTasks
        Set-MachineHostRegistrations Remove
        Assert-NoMachineHosts
        $hosts = Invoke-SetupProbe '--native-setup-remove-hosts'
        if (!$hosts.Success) { throw "Could not clear Focuser hosts-file blocks. $($hosts.Reason)" }
        Write-Entry $null
        Assert-Entry $null
    } else {
        Assert-Inventory $directory $Record.Next
        Assert-Entry $Record.NextEntry
        Assert-RegisteredHosts
        $tasks = $Record.Tasks
        if ($Record.Clean) {
            $tasks = @(foreach ($name in $recoveryTaskName, $taskName) {
                $task = Get-NativeTask $name
                if ($null -eq $task) { throw "Missing committed $name task." }
                [pscustomobject] @{ Name = $name; Enabled = $true; Definition = Get-TaskDefinition $task }
            })
        }
        if ($Trial) {
            Restore-Resident $true $Record.Id $Trial
            Restore-TaskStates $tasks
            $Record.InstallCommitted = $true
            try { Save-SetupJournal $Record }
            catch { $Record.InstallCommitted = $false; throw }
        } else {
            Restore-TaskStates $tasks
            Restore-Resident ($Record.WasRunning -or $Record.Clean)
            if (!$Record.Clean) { Restore-TaskStates $tasks }
        }
    }
    Remove-SetupTree $previous
    [IO.File]::Delete($journalFile)
}

function Undo-Setup($Record) {
    if ($Record.Clean) {
        if ((Get-SafeItem $directory) -or (Get-SafeItem $previous)) { throw 'An unexpected installation exists.' }
        Remove-CleanTasks
        Set-MachineHostRegistrations Remove
        Assert-NoMachineHosts
        Write-Entry $null
        Assert-Entry $null
    } else {
        if (Get-SafeItem $previous) {
            if (Get-SafeItem $directory) { throw 'Both the prior and active installation paths exist.' }
            Assert-Inventory $previous $Record.Prior -Baseline:$Record.Baseline
            Assert-TasksQuiesced $Record.Tasks
            if (@(Get-NativeProcesses).Count) { throw 'A Focuser process is still using the installation.' }
            [IO.Directory]::Move($previous, $directory)
        }
        Assert-Inventory $directory $Record.Prior -Baseline:$Record.Baseline
        Write-Entry $Record.PriorEntry
        Assert-Entry $Record.PriorEntry
        # An upgrade never writes the verified machine host defaults. The
        # previous directory contains the original manifest bytes.
        Assert-RegisteredHosts
        if ($Record.Schema -eq 2) {
            Restore-Resident $Record.WasRunning $Record.Id
        } else {
            Restore-TaskStates $Record.Tasks
            Restore-Resident $Record.WasRunning
        }
        Restore-TaskStates $Record.Tasks
        if (!$Record.WasRunning -and (Invoke-SetupCheck '--native-setup-ready')) {
            throw 'A Focuser resident started during restoration of a stopped installation.'
        }
    }
    if ($Record.Schema -eq 2) { Remove-SetupTree "$previous.rejected" }
    [IO.File]::Delete($journalFile)
}

function Complete-PublishedUpgrade($Record) {
    $trial = @{ Process = $null }
    try { Complete-Setup $Record $trial }
    catch {
        if ($Record.InstallCommitted) { throw }
        $failure = $_.Exception.Message
        Suspend-NativeTasks $Record.Tasks
        # Only stop the replacement started and held by this transaction.
        # An unknown process at the live path must never be terminated.
        if ($trial.Process -and !$trial.Process.HasExited) {
            try { $trial.Process.Kill() }
            catch { if (!$trial.Process.HasExited) { throw } }
            if (!$trial.Process.WaitForExit(5000)) { throw 'The failed replacement did not exit.' }
        }
        if (@(Get-NativeProcesses).Count) { throw "Could not roll back the unverified replacement while it is in use. $failure" }
        if ((Get-SetupDisposition $Record) -cne 'Published') { throw 'The published upgrade marker changed.' }
        $null = Get-ProtectedDirectory $previous
        Assert-Inventory $previous $Record.Prior
        [IO.Directory]::Move($directory, "$previous.rejected")
        Undo-Setup $Record
        return $failure
    } finally {
        if ($trial.Process) { $trial.Process.Dispose() }
    }
}

function Repair-PendingSetup {
    $file = Get-SafeItem $journalFile
    if ($null -eq $file) {
        if (Get-SafeItem $previous) { throw 'A prior build directory exists without a transaction journal.' }
        return
    }
    $record = [IO.File]::ReadAllText($file.FullName) | ConvertFrom-Json
    if ($record.Schema -notin 1, 2 -or $record.Sid -cne $sid -or $record.Id -cnotmatch '\A[0-9a-f]{32}\z' -or
        $record.Operation -cnotin 'Install', 'Uninstall' -or
        ($record.Schema -eq 2 -and ($record.Operation -cne 'Install' -or $record.Clean -or $record.Baseline))) {
        throw 'The pending transaction is unrecognized or belongs to another Windows account.'
    }
    $disposition = Get-SetupDisposition $record
    if ($disposition -eq 'Published') {
        $failure = Complete-PublishedUpgrade $record
        if ($failure) {
            [Console]::WriteLine("The prior installation state was restored and verified. $failure")
            return 'RolledBack'
        }
        [Console]::WriteLine('Finished and verified the previously published Focuser upgrade.')
        return 'Committed'
    }
    if ($disposition -eq 'Committed') {
        Complete-Setup $record
        [Console]::WriteLine('Finished and verified the previously committed Focuser transaction.')
        return 'Committed'
    } else {
        Undo-Setup $record
        [Console]::WriteLine('Verified restoration of the pre-transaction Focuser installation state.')
        return 'RolledBack'
    }
}

function New-SetupRecord([string] $Mode) {
    $entry = Read-Entry
    $hasDirectory = $null -ne (Get-SafeItem $directory)
    $clean = !$hasDirectory -and $null -eq $entry
    $prior = $null
    $baseline = $false
    $tasks = @()
    if ($clean) {
        if ($Mode -eq 'Uninstall' -or (Find-FocuserTask) -or (Find-FocuserTask $recoveryTaskName)) {
            throw 'No verified native installation was found, or a conflicting Focuser task exists.'
        }
        Assert-NoMachineHosts
        if (@(Get-NativeProcesses).Count) { throw 'Close the existing Focuser process before installing.' }
    } else {
        $marker = Get-SafeItem ([IO.Path]::Combine($directory, $identityFile))
        $baseline = $null -eq $marker
        $identity = if (!$baseline) { Get-BuildIdentity $marker.FullName }
        Assert-NativeEntry $entry $identity
        $prior = [pscustomobject] (Get-Inventory $directory -Baseline:$baseline)
        if ($baseline -and (Get-SafeItem ([IO.Path]::Combine($directory, $instanceFile)))) {
            throw 'Unexpected installed transaction marker without build identity.'
        }
        Assert-RegisteredHosts
        $tasks = @(foreach ($name in $recoveryTaskName, $taskName) {
            $task = Get-NativeTask $name
            if ($null -eq $task) { throw "The verified native installation is missing the $name task." }
            [pscustomobject] @{ Name = $name; Enabled = [bool] $task.Enabled; Definition = Get-TaskDefinition $task }
        })
    }
    $running = @()
    if (!$clean) {
        $running = @(Get-NativeProcesses | Where-Object {
            $_.ExecutablePath -ieq $installed -and $_.CommandLine -cnotmatch '\s--(?:slint-child|recovery-check)(?:\s|$)'
        })
        if ($running.Count -gt 1) { throw 'Multiple possible Focuser residents found. Retry once startup finishes.' }
        if ($running.Count -eq 1) {
            $probe = Invoke-SetupProbe '--native-setup-enrolled' $running[0].ProcessId
            if (!$probe.Success) { throw "Resident preflight failed (PID $($running[0].ProcessId)). $($probe.Reason)" }
        }
    }
    [pscustomobject] @{
        Schema = 1; Sid = $sid; Id = [guid]::NewGuid().ToString('N'); Operation = $Mode
        Clean = $clean; Baseline = $baseline; WasRunning = [bool] $running.Count
        ResidentPid = if ($running.Count) { $running[0].ProcessId } else { 0 }
        PriorEntry = $entry; Prior = $prior; Tasks = $tasks
        Next = $null; NextEntry = $null; UninstallCommitted = $false
    }
}

function Assert-NoMachineHosts {
    Set-MachineHostRegistrations Check
    foreach ($view in 'Registry64', 'Registry32') {
        $hive = [Microsoft.Win32.RegistryKey]::OpenBaseKey('LocalMachine', $view)
        try {
            foreach ($browser in $hostManifests.Keys) {
                $key = $hive.OpenSubKey("Software\$browser\NativeMessagingHosts\com.focuser.native")
                if ($null -ne $key) {
                    try {
                        if ($null -ne $key.GetValue('')) { throw "A Focuser native host is already registered for $browser ($view)." }
                    } finally { $key.Dispose() }
                }
            }
        } finally { $hive.Dispose() }
    }
}

function Stop-NativeForReplacement($Record, [string] $Payload) {
    $protected = $Record.Schema -eq 2
    $manual = $false
    if ($protected) {
        $busy = @(Get-NativeProcesses | Where-Object ExecutablePath -ine $installed)
        if ($busy.Count) {
            foreach ($process in $busy) {
                $action = if ($process.Name -ieq 'focuser-native.exe') { 'Close the browser using this host if it stays open.' }
                    else { 'Let this command finish.' }
                Write-Output "Waiting for $($process.Name) (PID $($process.ProcessId)). $action"
            }
            Wait-Bounded 90 {
                @(Get-NativeProcesses | Where-Object ExecutablePath -ine $installed).Count -eq 0
            } 'A process is still using the installation. Close it and retry setup.'
        }
        $priorMarker = Get-ProtectedFile ([IO.Path]::Combine($directory, $instanceFile))
        if ([IO.File]::ReadAllText($priorMarker.FullName) -cne $Record.PriorInstance) {
            throw 'The installed Focuser identity changed before shutdown.'
        }
        Assert-Inventory $Payload $Record.Next
    }
    if ($Record.WasRunning) {
        if ($Record.Baseline -and $Record.Operation -ceq 'Install') {
            throw 'This installed Focuser cannot automatically shut down for this upgrade with watchdog recovery. Wait for protection to end or unlock it through Focuser, use Quit from the tray, then rerun setup.'
        }
        $reply = if ($protected) {
            Invoke-SetupProbe '--native-setup-upgrade-shutdown' "$($Record.ResidentPid) $($Record.Id)" 25000 $Record
        } else { Invoke-SetupProbe '--native-setup-shutdown' $Record.ResidentPid 25000 }
        if (!$reply.Success) {
            if ($protected -or $reply.Reason -cne 'Installed Focuser does not support automatic upgrade shutdown.') {
                if (!$reply.Reason) { throw 'Focuser did not authorize shutdown. Save the setup details and retry once the resident is ready.' }
                throw $reply.Reason
            }
            Write-Output $reply.Reason
            $manual = $true
        }
    }
    if ($manual) {
        Write-Output 'Close any Focuser window, then use Quit from the tray. If Focuser is locked, wait for its protection to end or unlock it through Focuser.'
    }
    $seconds = if ($protected -and !$manual) { 8 } else { 90 }
    Write-Output "Waiting up to $seconds seconds for installation processes to exit."
    Wait-Bounded $seconds { @(Get-NativeProcesses).Count -eq 0 } 'An installation process or browser host is still running. Wait for it to exit, then retry setup.'
    if ($Record.WasRunning) {
        $exited = if ($protected) { Invoke-SetupCheck '--native-setup-upgrade-exit' $Record.Id }
            else { Invoke-SetupCheck '--native-setup-authorized-exit' }
        if (!$exited) { throw 'Focuser did not record an authorized exit. Start Focuser normally and retry setup.' }
    }
    # A refusal leaves both tasks untouched. The upgrade marker suppresses
    # crash recovery while the live coordinator prepares to suspend the tasks.
    Suspend-NativeTasks $Record.Tasks
}

function Complete-NativeUserRemoval([bool] $RemoveData) {
    if ((Get-SafeItem $directory) -or (Get-SafeItem $journalFile) -or (Get-SafeItem $previous)) {
        throw 'Machine removal is incomplete. Account cleanup was skipped. See the maintenance details before retrying.'
    }
    Write-Output 'Removing Focuser shortcuts for your Windows account.'
    $shortcuts = Invoke-SetupProbe '--native-setup-clean-user' 'shortcuts' 20000
    if (!$shortcuts.Success) {
        throw "Focuser was removed from Windows, but shortcut cleanup failed. Check the Focuser shortcuts in your Start Menu and Desktop and remove any that still target the removed program. Requested data removal was skipped. $($shortcuts.Reason)"
    }
    if ($RemoveData) {
        Write-Output 'Removing Focuser application data for your Windows account.'
        $data = Invoke-SetupProbe '--native-setup-clean-user' 'data' 20000
        if (!$data.Success) {
            throw "Focuser was removed from Windows, but some application data may remain. Close programs using the data and check your Focuser data folder (%APPDATA%\focuser\Focuser\data) for redirected, linked, or inaccessible items. $($data.Reason)"
        }
    }
}

function Invoke-NativeReplacement($Record, [string] $Payload) {
    if ($Record.Clean) {
        Write-Output 'Preparing machine-wide browser integration and account startup.'
        Invoke-MachineStartup -PrepareDisabledTasks
    } else {
        Write-Output 'Waiting for authorized Focuser maintenance shutdown.'
        Stop-NativeForReplacement $Record $Payload
        Assert-TasksQuiesced $Record.Tasks
        Assert-Entry $Record.PriorEntry
        Assert-RegisteredHosts
        Assert-Inventory $directory $Record.Prior -Baseline:$Record.Baseline
        if (@(Get-NativeProcesses).Count) { throw 'A Focuser process started during maintenance.' }
        # Namespace move preserves the entire previous layout. A running image
        # or open non-share-delete handle must never be forced out of the way.
        [IO.Directory]::Move($directory, $previous)
        Assert-TasksQuiesced $Record.Tasks
        if (@(Get-NativeProcesses).Count) { throw 'A Focuser process raced retirement of the previous image.' }
    }
    if ($Record.Operation -eq 'Uninstall') {
        $Record.UninstallCommitted = $true
        Save-SetupJournal $Record
    } else {
        Write-Output 'Installing and verifying program files.'
        Write-Entry $Record.NextEntry
        Assert-Entry $Record.NextEntry
        Assert-RegisteredHosts
        Assert-Inventory $Payload $Record.Next
        # The marker distinguishes an atomic publication from an interrupted
        # move. A protected upgrade commits only after verification.
        [IO.Directory]::Move($Payload, $directory)
    }
}

function Open-InstalledFocuser([string] $IdentityDigest) {
    if ((Get-Digest ([IO.Path]::Combine($directory, $identityFile))) -cne $IdentityDigest) {
        throw 'The installed Focuser build changed before completion.'
    }
    $identity = Get-BuildIdentity ([IO.Path]::Combine($directory, $identityFile))
    Assert-NativeEntry (Read-Entry) $identity
    # Use the existing setup start when a cold launch would need consent.
    # Activate through the same resident request as a Start Menu launch.
    $activation = 'resident'
    if (!(Invoke-SetupCheck '--native-setup-ready')) {
        $task = Get-NativeTask $taskName
        if ($null -eq $task) { throw 'The protected Focuser startup task is missing.' }
        if ($task.Enabled) { Restore-Resident $true }
        else { $activation = 'desktop' }
    }
    $reply = Invoke-SetupProbe '--native-setup-activate' $activation 25000
    if (!$reply.Success) { throw "Focuser could not activate its window. $($reply.Reason)" }
}

function Invoke-NativeSetup([string] $Mode, [string] $IdentityDigest, [bool] $RemoveData = $false) {
    $programFiles = [IO.DirectoryInfo] [Environment]::GetFolderPath('ProgramFiles')
    for ($ancestor = $programFiles.Parent; $null -ne $ancestor; $ancestor = $ancestor.Parent) {
        $null = Get-SafeItem $ancestor.FullName 0x500C0040
    }
    $null = Get-ProtectedDirectory $programFiles.FullName
    $workspace = [IO.Path]::Combine($programFiles.FullName, 'Focuser Machine Setup')
    $null = Get-ProtectedDirectory $workspace
    $bootstrap = [Diagnostics.Process]::GetProcessById($MaintenancePid).MainModule.FileName
    $stage = [IO.Path]::GetDirectoryName($bootstrap)
    $null = Get-ProtectedDirectory $stage
    $null = Get-ProtectedFile $bootstrap
    $nsisPid = (Get-CimInstance -ClassName Win32_Process -Filter "ProcessId=$MaintenancePid" -OperationTimeoutSec 5).ParentProcessId
    $journalFile = [IO.Path]::Combine($workspace, 'transaction.json')
    $previous = [IO.Path]::Combine($workspace, 'previous')
    $lockFile = [IO.Path]::Combine($workspace, 'operation.lock')
    $null = Get-SafeItem $lockFile
    try { $lock = [IO.File]::Open($lockFile, 'OpenOrCreate', 'ReadWrite', 'None') }
    catch [IO.IOException] { throw 'Another Focuser install or uninstall is in progress. Wait for it to finish, then retry.' }
    try {
        $machineRegistry = [Microsoft.Win32.RegistryKey]::OpenBaseKey('LocalMachine', 'Registry64')
        try {
            if ($Mode -ceq 'Open') {
                if (Get-SafeItem $journalFile) { throw 'Focuser maintenance is still pending.' }
                $null = Get-ProtectedDirectory $directory
                Open-InstalledFocuser $IdentityDigest
                return
            }
            $manual = "Sign in to the original Windows desktop account, use tray Quit if available, close the browsers and Focuser CLI, then rerun the same native installer as administrator. Keep $journalFile and $previous intact. If recovery still fails, save the setup details and the journal for support before launching Focuser or editing its tasks, registry, or data."
            try { $recovery = Repair-PendingSetup }
            catch { throw "Pending native setup recovery could not be verified. $($_.Exception.Message) $manual" }
            if ($recovery -eq 'RolledBack') { throw 'The prior installation state was restored. Run setup again to retry the requested operation.' }
            if ($recovery -eq 'Committed') {
                if ($Mode -eq 'Uninstall') { Complete-NativeUserRemoval $RemoveData }
                return
            }

            $payload = [IO.Path]::Combine($stage, 'payload')
            $record = New-SetupRecord $Mode
            if ($Mode -eq 'Uninstall' -and (Get-Digest ([IO.Path]::Combine($directory, $identityFile))) -cne $IdentityDigest) {
                throw 'The installed Focuser build changed. Start removal again from Windows Settings.'
            }
            if ($Mode -eq 'Install') {
                $null = Get-ProtectedDirectory $payload
                $identityPath = [IO.Path]::Combine($payload, $identityFile)
                if ((Get-Digest $identityPath) -cne $IdentityDigest) { throw 'Packaged build identity checksum mismatch.' }
                $identity = Get-BuildIdentity $identityPath
                if ((Get-Digest $bootstrap) -cne $identity.binaries.'focuser-ui.exe') { throw 'Setup helper checksum mismatch.' }
                $uninstaller = Get-ProtectedFile ([IO.Path]::Combine($payload, 'uninstall.exe'))
                if ($uninstaller.Length -lt 1024) { throw 'The generated NSIS uninstaller is incomplete.' }
                Write-NativeHostManifests $payload
                [IO.File]::WriteAllText([IO.Path]::Combine($payload, $instanceFile), $record.Id)
                $record.Next = [pscustomobject] (Get-Inventory $payload)
                $record.NextEntry = New-NativeEntry $identity
                if (!$record.Clean -and !$record.Baseline -and $record.PriorEntry.SourceSHA -cne $identity.sourceSha) {
                    $record.Schema = 2
                    $priorMarker = Get-ProtectedFile ([IO.Path]::Combine($directory, $instanceFile))
                    $record | Add-Member NoteProperty PriorInstance ([IO.File]::ReadAllText($priorMarker.FullName))
                    $record | Add-Member NoteProperty InstallCommitted $false
                }
                $action = if ($record.Clean) { 'Installing' } elseif ($record.PriorEntry.SourceSHA -ceq $identity.sourceSha) { 'Repairing' } else { 'Upgrading to' }
                Write-Output "$action Focuser $($identity.applicationVersion) ($($identity.sourceSha))."
            }
            Save-SetupJournal $record
            try {
                Invoke-NativeReplacement $record $payload
                Write-Output 'Verifying registration and restoring normal operation.'
                if ($record.Schema -eq 2) {
                    $failure = Complete-PublishedUpgrade $record
                    if ($failure) { throw $failure }
                }
                else { Complete-Setup $record }
            } catch {
                $failure = $_.Exception.Message
                try { $recovery = Repair-PendingSetup }
                catch { throw "Setup stopped: $failure Recovery could not be verified: $($_.Exception.Message) $manual" }
                if ($recovery -ne 'Committed') {
                    throw "Setup stopped: $failure The prior installation state was restored and verified."
                }
            }
            if ($Mode -eq 'Uninstall') { Complete-NativeUserRemoval $RemoveData }
        } finally { $machineRegistry.Dispose() }
    } finally { $lock.Dispose() }
}
