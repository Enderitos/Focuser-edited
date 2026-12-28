# Stage 7C strict runtime on interactive Windows x64

Use the [original attested ZIP](https://github.com/Enderitos/Focuser-edited/actions/runs/52227553052/artifacts/18022468619) on an isolated Windows x64 test system on AC. Stay signed in as the same administrator account with a normal unelevated Explorer desktop. Keep Defender real-time protection enabled. Leave installed Focuser files and tasks alone. Use Git, current GitHub CLI, and 64-bit Windows PowerShell 5.1. Stop on a detection, failed check, or execution policy block.

## 1. Verify in ordinary PowerShell

Paste the block into the interactive shell. The signer digest and ref identify the workflow run. The manifest inside the attested ZIP binds it to the separately checked-out application source.

```powershell
$ErrorActionPreference = 'Stop'
$repo = 'Enderitos/Focuser-edited'
$ref = 'refs/heads/codex/slint-stage-7c-strict-runtime'
$source = 'bab536ea874cea632512fa9a38f31ead39f528a7'
$workflow = '4ddc03ccfd1d3e4ff8d01cbf9a1da08da3aff876'
$run = '52227553052'
$attempt = '1'
$artifact = '18022468619'
$zipSha = 'c68efd224616c9b7532434b8883a52f0f3fc004b6fbaedf840c4a0b0c76c673e'
$exePin = 'a6e453c93cba34aede6dfce08e8902a57a28b728394f1fd0786458cafd52936a'
$wrapperRevision = '3312f856cd2ae425253cfdb54f9d6a2d898bdfe5'
$wrapperSha = '0171bb3ff51ec99a1cf7f7bd0ad8b1f31aac62ede73d40923caa92c79769aa89'
$zip = (Get-Item -LiteralPath (Read-Host 'Full path to the original artifact ZIP')).FullName
if ((Get-FileHash -Algorithm SHA256 -LiteralPath $zip).Hash -ine $zipSha) {
    throw 'ZIP digest mismatch.'
}
$proof = gh attestation verify $zip --repo $repo `
    --signer-workflow "$repo/.github/workflows/windows-slint-strict-runtime.yml" `
    --signer-digest $workflow --source-digest $workflow --source-ref $ref `
    --deny-self-hosted-runners --predicate-type 'https://slsa.dev/provenance/v1' --format json
if ($LASTEXITCODE -ne 0) { throw 'Attestation verification failed.' }
$invocation = "https://github.com/$repo/actions/runs/$run/attempts/$attempt"
$subject = "focuser-slint-strict-$run-$attempt-$artifact.zip"
$results = ConvertFrom-Json -InputObject ($proof -join [Environment]::NewLine)
$verified = @($results | Where-Object {
    $_.verificationResult.signature.certificate.runInvocationURI -ceq $invocation -and
    @($_.verificationResult.statement.subject | Where-Object {
        $_.name -ceq $subject -and $_.digest.sha256 -ieq $zipSha
    }).Count -eq 1
})
if (!$verified.Count) { throw 'Verified attestation does not identify this run, attempt and artifact.' }

Add-Type -AssemblyName System.IO.Compression.FileSystem
$archive = [IO.Compression.ZipFile]::OpenRead($zip)
try {
    $entries = @($archive.Entries | ForEach-Object { $_.FullName } | Sort-Object)
    if (($entries -join ',') -cne 'focuser-slint-test.exe,manifest.json') {
        throw 'Unexpected artifact contents.'
    }
} finally {
    $archive.Dispose()
}
$scratch = Join-Path $env:LOCALAPPDATA ('FocuserSlintVerify-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $scratch | Out-Null
$payload = Join-Path $scratch 'payload'
Expand-Archive -LiteralPath $zip -DestinationPath $payload
$manifest = Get-Content -Raw -LiteralPath (Join-Path $payload 'manifest.json') | ConvertFrom-Json
$build = 'test --locked --release --target x86_64-pc-windows-msvc -p focuser-ui --no-default-features --features native-slint --bin focuser-ui --no-run --message-format=json'
if ($manifest.repository -cne $repo -or $manifest.source_sha -cne $source -or
    $manifest.workflow_sha -cne $workflow -or
    $manifest.workflow_ref -cne "$repo/.github/workflows/windows-slint-strict-runtime.yml@$ref" -or $manifest.run_id -cne $run -or
    $manifest.run_attempt -cne $attempt -or $manifest.target -cne 'x86_64-pc-windows-msvc' -or
    $manifest.rustc -cnotcontains 'release: 1.100.1' -or
    $manifest.rustc -cnotcontains 'host: x86_64-pc-windows-msvc' -or
    ($manifest.cargo_args -join ' ') -cne $build -or $manifest.executable.name -cne 'focuser-slint-test.exe') {
    throw 'Unexpected build manifest.'
}
$exe = Join-Path $payload 'focuser-slint-test.exe'
$exeSha = (Get-FileHash -Algorithm SHA256 -LiteralPath $exe).Hash
if ($exeSha -ine $manifest.executable.sha256 -or $exeSha -ine $exePin) { throw 'Executable digest mismatch.' }

# Verify the lockfile at the attested workflow revision.
$checkout = Join-Path $scratch 'workflow'
git clone -q --no-checkout --single-branch --branch codex/slint-stage-7c-strict-runtime "https://github.com/$repo.git" $checkout
if ($LASTEXITCODE -ne 0) { throw 'Git clone failed.' }
git -C $checkout -c core.autocrlf=false checkout -q --detach $workflow
if ($LASTEXITCODE -ne 0) { throw 'Workflow checkout failed.' }
git -C $checkout diff --quiet $source $workflow -- Cargo.lock
if ($LASTEXITCODE -ne 0) { throw 'Cargo.lock differs from the pinned source.' }
$lockPath = Join-Path $checkout 'Cargo.lock'
$lockHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $lockPath).Hash
# Windows runners can materialize the same Git blob with CRLF line endings.
$lockText = [IO.File]::ReadAllText($lockPath).Replace("`r`n", "`n").Replace("`n", "`r`n")
$hasher = [Security.Cryptography.SHA256]::Create()
try {
    $crlfHash = [BitConverter]::ToString($hasher.ComputeHash([Text.Encoding]::UTF8.GetBytes($lockText))).Replace('-', '')
} finally {
    $hasher.Dispose()
}
if ($manifest.cargo_lock_sha256 -ine $lockHash -and $manifest.cargo_lock_sha256 -ine $crlfHash) {
    throw 'Cargo.lock digest mismatch.'
}
# Retrieve the separately pinned Stage 6D reference wrapper without CRLF conversion.
git -C $checkout fetch -q origin refs/heads/codex/slint-stage-6d-strict-runtime
if ($LASTEXITCODE -ne 0) { throw 'Reference wrapper fetch failed.' }
git -C $checkout -c core.autocrlf=false checkout -q --detach $wrapperRevision
if ($LASTEXITCODE -ne 0) { throw 'Reference wrapper checkout failed.' }
$wrapper = Join-Path $checkout 'crates\focuser-ui\nsis\slint-scheduled.test.ps1'
if ((Get-FileHash -Algorithm SHA256 -LiteralPath $wrapper).Hash -ine $wrapperSha) {
    throw 'Wrapper digest mismatch.'
}
$manifest.pe_dependencies
[pscustomobject]@{ Exe = $exe; ExeSha = $exeSha; Wrapper = $wrapper; WrapperSha = $wrapperSha; Scratch = $scratch }
```

If an imported MSVC runtime DLL is missing, obtain Microsoft's official x64 Visual C++ Redistributable. Have a policy-approved code-signing authority sign a copy of the verified wrapper and supply the signer's thumbprint through a trusted channel. This handoff includes the pinned wrapper source and an attested test executable. An Authenticode-signed wrapper is a prerequisite for the elevated block. Without a signed copy accepted by your existing policy, stop before block 2.

## 2. Validate in elevated PowerShell

Open 64-bit Windows PowerShell as administrator from the same account. Paste the block into the interactive shell. Use the paths from block 1 and the signed copy. The signature and verified script body are both checked inside protected staging before invocation.

```powershell
$ErrorActionPreference = 'Stop'
$wrapper = Read-Host 'Policy-approved Authenticode-signed copy of the wrapper'
$reference = Read-Host 'Verified unsigned reference Wrapper path from block 1'
$signer = (Read-Host 'Approved code-signing certificate thumbprint from your signing authority').Replace(' ', '')
$wrapperSha = '0171bb3ff51ec99a1cf7f7bd0ad8b1f31aac62ede73d40923caa92c79769aa89'
$exe = Read-Host 'Verified Exe path'
$exeSha = 'a6e453c93cba34aede6dfce08e8902a57a28b728394f1fd0786458cafd52936a'
$admins = [Security.Principal.SecurityIdentifier]::new('S-1-5-32-544')
$acl = [Security.AccessControl.DirectorySecurity]::new()
$acl.SetOwner($admins)
$acl.SetAccessRuleProtection($true, $false)
foreach ($account in 'S-1-5-32-544','S-1-5-18','S-1-3-4') {
    $sid = [Security.Principal.SecurityIdentifier]::new($account)
    $rights = if ($account -eq 'S-1-3-4') { 'ReadPermissions' } else { 'FullControl' }
    $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
        $sid, $rights, 'ContainerInherit,ObjectInherit', 'None', 'Allow'))
}
$boot = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) ('Focuser-SlintWrapper-' + [guid]::NewGuid().ToString('N'))
Write-Host "Wrapper staging directory $boot"
if (Test-Path -LiteralPath $boot) { throw 'Wrapper staging directory already exists.' }
$null = [IO.Directory]::CreateDirectory($boot, $acl)
try {
    $trusted = Join-Path $boot 'slint-scheduled.test.ps1'
    [IO.File]::Copy($wrapper, $trusted)
    $refCopy = Join-Path $boot 'wrapper-reference.txt'
    [IO.File]::Copy($reference, $refCopy)
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $refCopy).Hash -ine $wrapperSha) {
        throw 'Staged reference wrapper digest mismatch.'
    }
    $signature = Get-AuthenticodeSignature -LiteralPath $trusted
    if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Thumbprint -ine $signer) {
        throw 'The staged wrapper lacks a valid Authenticode signature from the approved signer.'
    }
    $body = [IO.File]::ReadAllText($trusted).Replace("`r`n", "`n")
    $tail = [regex]::Match($body, '(?m)^# SIG # Begin signature block\n(?:# [A-Za-z0-9+/=]+\n)+# SIG # End signature block\n?\z')
    $expected = [IO.File]::ReadAllText($refCopy).Replace("`r`n", "`n").TrimEnd([char]10)
    if (!$tail.Success -or $body.Substring(0, $tail.Index).TrimEnd([char]10) -cne $expected) {
        throw 'Signed wrapper body differs from the pinned reference.'
    }
    $signedHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $trusted).Hash
    $evidence = Join-Path $boot 'runtime.log'
    Start-Transcript -LiteralPath $evidence -NoClobber
    try {
        Write-Host "Signed wrapper SHA-256: $signedHash. Approved signer: $signer"
        $before = @((Get-MpThreatDetection) | ForEach-Object { "$($_.DetectionID)|$($_.LastThreatStatusChangeTime)" })
        & $trusted -ExecutablePath $exe -ExpectedSha256 $exeSha
        $new = @((Get-MpThreatDetection) | Where-Object { "$($_.DetectionID)|$($_.LastThreatStatusChangeTime)" -cnotin $before })
        if ($new.Count) { throw 'Defender recorded a new or updated detection. Stop and retain the evidence.' }
        Write-Host 'Defender reports no new or updated detections during this run.'
    } finally {
        Stop-Transcript
    }
} finally {
    try {
        if ($evidence -and (Test-Path -LiteralPath $evidence)) {
            Write-Host 'Copy the following transcript from the console before closing this window.'
            Get-Content -LiteralPath $evidence | Write-Host
        }
    } finally {
        Remove-Item -LiteralPath $boot -Recurse -Force
        if (Test-Path -LiteralPath $boot) { throw 'The wrapper staging directory still exists.' }
        Write-Host "Wrapper staging removed: $boot"
    }
}
```

Retain the transcript with the verified executable SHA-256, elevated owner, authenticated unelevated child, normal window close, IPC `Ok(())`, child exit, exact libtest pass marker, task result `0x00000000` with zero instances, temporary task removal, staging cleanup and Defender status. Remove the verification scratch folder and downloaded ZIP when finished. After abrupt interruption, recover only the printed GUID task and staging paths using the [existing cleanup procedure](slint-strict-runtime.md#3-confirm-the-result-and-clean-up).
