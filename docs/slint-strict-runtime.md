# Run the attested Slint test on Windows x64

The Windows workflow compiles source `fdda47de4d8eede96d3646ba275e3d8faad44939`. You need Git, a current GitHub CLI with `gh attestation verify` (a portable copy is sufficient), and 64-bit Windows PowerShell 5.1. Sign in as the same administrator account whose normal Explorer desktop runs unelevated. Keep the desktop unlocked, the PC on AC power, and Defender real-time protection enabled. Leave your existing Focuser installation and tasks in place. Stop on a Defender detection, policy block, or failed verification.

## 1. Verify as the desktop user

Use the artifact link and trusted workflow SHA, run ID, attempt, artifact ID, ZIP SHA-256 and wrapper SHA-256 supplied with the build. Download the original ZIP through GitHub while signed in. In ordinary PowerShell, run the following. It checks GitHub-hosted SLSA provenance for the exact ZIP and checks the payload against the verified manifest. The signer and GitHub source digests identify the workflow invocation, while the signed manifest separately identifies the checkout compiled by that workflow.

```powershell
$ErrorActionPreference = 'Stop'
$repo = 'Enderitos/Focuser-edited'
$ref = 'refs/heads/codex/slint-strict-runtime'
$source = 'fdda47de4d8eede96d3646ba275e3d8faad44939'
$workflow = Read-Host 'Trusted workflow SHA'
$run = Read-Host 'Run ID'
$attempt = Read-Host 'Run attempt'
$artifact = Read-Host 'Artifact ID'
$zipSha = Read-Host 'Expected ZIP SHA-256'
$wrapperSha = Read-Host 'Expected wrapper SHA-256'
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
    $manifest.workflow_sha -cne $workflow -or $manifest.run_id -cne $run -or
    $manifest.run_attempt -cne $attempt -or $manifest.target -cne 'x86_64-pc-windows-msvc' -or
    $manifest.rustc -cnotcontains 'release: 1.100.1' -or
    $manifest.rustc -cnotcontains 'host: x86_64-pc-windows-msvc' -or
    ($manifest.cargo_args -join ' ') -cne $build -or $manifest.executable.name -cne 'focuser-slint-test.exe') {
    throw 'Unexpected build manifest.'
}
$exe = Join-Path $payload 'focuser-slint-test.exe'
$exeSha = (Get-FileHash -Algorithm SHA256 -LiteralPath $exe).Hash
if ($exeSha -ine $manifest.executable.sha256) { throw 'Executable digest mismatch.' }

# Obtain the wrapper from the verified workflow revision, without line-ending conversion.
$checkout = Join-Path $scratch 'workflow'
git clone -q --no-checkout --single-branch --branch codex/slint-strict-runtime "https://github.com/$repo.git" $checkout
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
$wrapper = Join-Path $checkout 'crates\focuser-ui\nsis\slint-scheduled.test.ps1'
if ((Get-FileHash -Algorithm SHA256 -LiteralPath $wrapper).Hash -ine $wrapperSha) {
    throw 'Wrapper digest mismatch.'
}
$manifest.pe_dependencies
[pscustomobject]@{ Exe = $exe; ExeSha = $exeSha; Wrapper = $wrapper; WrapperSha = $wrapperSha; Scratch = $scratch }
```

If the manifest lists `VCRUNTIME140.dll` or another MSVC runtime DLL absent from `[Environment]::SystemDirectory`, use Microsoft's official x64 Visual C++ Redistributable before running. The compiler and build tools are unnecessary.

## 2. Run from the same account's elevated desktop shell

From the ordinary 64-bit Windows PowerShell session, open an elevated shell with `Start-Process (Join-Path $PSHOME 'powershell.exe') -ArgumentList '-NoProfile' -Verb RunAs`. Use the same desktop account. Enter the values printed in step 1. The short bootstrap verifies the wrapper inside an administrator-owned, protected directory before executing it under your normal PowerShell policy. The wrapper separately stages and rehashes the executable under Program Files, grants the desktop token read/execute access to that image, and permits the child to create diagnostic files in a separate directory. The owner’s libtest result log stays in the protected directory. The original test filters, task settings, and pass conditions apply.

```powershell
$ErrorActionPreference = 'Stop'
$wrapper = Read-Host 'Verified Wrapper path'
$wrapperSha = Read-Host 'Verified WrapperSha'
$exe = Read-Host 'Verified Exe path'
$exeSha = Read-Host 'Verified ExeSha'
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
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $trusted).Hash -ine $wrapperSha) {
        throw 'Staged wrapper digest mismatch.'
    }
    $evidence = Join-Path $boot 'runtime.log'
    Start-Transcript -LiteralPath $evidence -NoClobber
    try {
        & $trusted -ExecutablePath $exe -ExpectedSha256 $exeSha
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
    }
}
```

## 3. Confirm the result and clean up

Copy and send the console transcript with the executable SHA-256, the exact `ok platform::slint_process::tests::scheduled_owner_opens_unelevated_slint_window` line, `Scheduled Slint runtime validation passed.`, and the staging cleanup message. The wrapper unregisters its temporary task and removes its protected scratch directory on normal exit or failure. The bootstrap removes its own protected directory. Afterward, remove the verification scratch directory from step 1 and the downloaded ZIP when you no longer need them. Retain the transcript.

If Windows or PowerShell stopped abruptly, use the console output or the protected `runtime.log` in the printed wrapper staging directory to recover the exact test task name and the two protected directory paths. From the same elevated shell, remove only the printed GUID task after confirming its single action points to the exact test executable in that run's printed staging directory. Then remove the two printed scratch directories. Re-run from step 1 for fresh evidence. Existing `\Focuser` and `\Focuser Recovery` tasks are outside this procedure.

## Previous live result

**FAILED** on a personal Windows PC with Defender and real-time protection enabled. Source `89370d21577e45e9b1831f1d78dc289066dbb959`, run `51912119752`, artifact `17898880563`. Provenance and hashes passed. The elevated owner in session 1 authenticated the unelevated child, then the test timed out waiting for normal closure and IPC shutdown after posting `WM_CLOSE`. Task result `0x00000065`. The operator confirmed cleanup and reported no Defender detection.

The original HWND search kept the last visible window owned by the child. Winit's untitled event-target helper qualifies for that search even though it is a zero-size, transparent tool window. The corrected fixture requires the Websites caption `Focuser` in addition to visibility and child PID and logs IPC completion and process exit separately. A fresh strict run is required for the corrected source. [Failed run's artifact](https://github.com/Enderitos/Focuser-edited/actions/runs/51912119752/artifacts/17898880563)

## Corrected live result

**PASSED** on December 26, 2026, on the user's personal Windows PC with Defender and real-time protection enabled throughout.

- Source `fdda47de4d8eede96d3646ba275e3d8faad44939`
- Workflow `08478d096d52be3c1b980929adeb6e23a9c1a154`, run `51924599780`, attempt `1`, artifact `17903321179`
- Executable SHA-256 `7912a0f54603ed79ac8c4a2a2fe9205f53886cff0260ef0ae4f503821b1f5a53`

The operator reported successful provenance, manifest, executable, and wrapper checks. The supplied transcript recorded an elevated owner in interactive session 1, successful authentication of the unelevated child, the Websites HWND, normal window closure, IPC ending with `Ok(())`, and successful child event-loop return and process exit. It contains the exact libtest pass line and confirms protected staging cleanup with Defender enabled. [Attested strict test artifact](https://github.com/Enderitos/Focuser-edited/actions/runs/51924599780/artifacts/17903321179)

This validates the strict runtime for the stated source. The installer and the official browser extensions still require personal live checks. The existing distribution hold applies.

The exact-source installer prerequisites passed in [Slint preview and provenance run 51926936635](https://github.com/Enderitos/Focuser-edited/actions/runs/51926936635) and [native tray and uninstall run 51926936654](https://github.com/Enderitos/Focuser-edited/actions/runs/51926936654), both attempt 1. The candidate retains selected-rule loading, model reuse and deduplicated refreshes, Intentional Override improvements, and the startup task battery settings.

## Consolidated Stage 4B and animated answer-field candidate

**PASSED** on December 26, 2026, on the operator's personal Windows PC. The transcript records the elevated scheduled owner in interactive session 1, authenticated unelevated Slint child readiness, the Websites window handle, a normal window-close request, IPC returning `Ok(())`, and normal event-loop and process exit. It records the exact libtest pass, cleanup of both protected staging directories, and Defender and real-time protection enabled with no detection reported.

- Source `eba8a07e272d3ac996d95fd783c8e1487592118d`
- Workflow `41e74a691d69fb9941d1a3e94023583b43b0fa4c`, run `51942066167`, attempt 1, artifact `17909904041`. [Attested strict test artifact](https://github.com/Enderitos/Focuser-edited/actions/runs/51942066167/artifacts/17909904041)
- Executable SHA-256 `d02f71a812094dc9a035ea85727b77db890570f076b7834809e8c669a807911c`, checked against the downloaded test ZIP.
- Supplied transcript SHA-256 `7e43115a1287bc56bf7b55cf32d8db212e7abb3bb2ca408dbc2d38a4e3cf3447`.

The exact candidate passed both Windows CI prerequisites on attempt 1. [Slint preview and provenance](https://github.com/Enderitos/Focuser-edited/actions/runs/51942044687) · [Native tray and uninstall](https://github.com/Enderitos/Focuser-edited/actions/runs/51942044675)

Packaging is approved for this exact source for the operator's personal testing. The installer and official browser extensions still require personal live checks. The distribution hold remains in effect.

## Consolidated startup timing candidate

**PASSED** on the operator’s Windows PC on AC power on December 27, 2026 (local date). The supplied transcript records a fresh highest-privilege scheduled run, exact libtest pass, authenticated unelevated child, normal Websites close, IPC shutdown, child exit, task and staging cleanup, and Defender enabled with no reported detection.

- Source `4331c6604f2f8e952139809ff701e8409203570e`, workflow `fd67645df88585179123f24e1cf98367bc068258`, run `51984123244`, attempt 1, artifact `17925508636`. [Attested strict test ZIP](https://github.com/Enderitos/Focuser-edited/actions/runs/51984123244/artifacts/17925508636)
- Test executable SHA-256 `a778afeb9c2069d5cb568735a7e93c2b337010f1538031ab0a50f7f17bc9c3d3`. Supplied transcript SHA-256 `4f33e8a1396e87d6f572d02505509a6f4cc650f91d6698a62222cd987a0cb4a4`.

The earlier inconclusive attempts are consistent with the temporary test task’s default battery launch restrictions. Their evidence did not establish the cause. Run this procedure on AC power. The strict fixture does not set the production task’s explicit battery settings, so this pass does not validate production startup on battery. The unsigned launcher rejection remains a separate policy block.

The exact source passed [Slint preview and provenance](https://github.com/Enderitos/Focuser-edited/actions/runs/51984123638) and [native tray and uninstall](https://github.com/Enderitos/Focuser-edited/actions/runs/51984123629) on attempt 1. Packaging is approved for personal Windows testing of this exact source. The distribution hold remains in effect.

### Stage 5C strict interactive runtime passed

The protected transcript excerpt identifies source `7a02ebf636830e1365aaf00f288adce54f5177a5`, workflow `ae8aec9f3cf1498d09a21f559ec6fef4cf348159`, run `52076604332`, attempt 1, artifact `17963157002`. [Attested strict test ZIP](https://github.com/Enderitos/Focuser-edited/actions/runs/52076604332/artifacts/17963157002)

- ZIP SHA-256 `ef74fa6d63f14e04fd09b70a746a8661caac027c1c4affde6bd3387bc9beb847`.
- Executable SHA-256 `3c2264f0a01ab2bb89e7440816e642b9bb3bfd8bc95c533661009f6fc75131e4`.
- AC power confirmed. The scheduler recorded a fresh completed instance, zero active instances, exit `0x00000000`, and the exact `ok platform::slint_process::tests::scheduled_owner_opens_unelevated_slint_window` marker.
- The elevated owner in interactive session 1 authenticated the unelevated Slint child. The Websites window closed normally, IPC returned `Ok(())`, and the child's event loop and process exited.
- The temporary task and staging were removed. Defender remained enabled and reported no detection. The AC result applies to the fixture. Production startup on battery requires separate evidence.

The distribution hold applies.
