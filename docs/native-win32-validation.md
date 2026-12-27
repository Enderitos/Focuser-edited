# Native Win32 validation

## Live startup

- Automatic startup passed in the latest live sign-in with the installed `250611a` prototype, without manually launching Focuser.
- The earlier missed startup may have occurred on battery. Its cause has not been confirmed on the test PC.
- At that milestone, battery-powered sign-in and continued operation when switching from AC to battery still awaited live verification.

## Slint Websites proof of concept

The user reported successful installation and personal testing of the Slint Websites interface and the website-management interactions delivered in the proof of concept. They also reported automatic startup working, including on battery. Continued operation across an AC-to-battery transition was not reported.

| Observed state | User-reported RAM |
| --- | --- |
| Preview open | About 20.8 MB |
| After repeated opens and closes | About 6.2 MB |
| After 10 minutes closed | About 5.8 MB |
| After restarting without opening the UI | About 1.2 MB |
| After opening, closing and letting the process settle | About 3 MB |

Reported CPU usage was 0–0.3% with the preview closed and 0–0.4% with it open. These are preliminary observations. The RAM counter, CPU normalization, sample length, and baseline conditions were not recorded. The figures cannot establish the private-memory targets, the idle CPU target, or resource retention over 50 controlled cycles.

## Modern Websites and Block Lists

The user reported that core Websites and Block Lists workflows passed on Windows. Independent lists, protected lists, and classic policy dialogs targeting the selected list passed. Background website blocking and automatic startup also passed.

The user observed about 15.2 MB with the UI open and 5.8 MB with it closed. These are preliminary readings. The process memory counter, baseline, timing, idle CPU, and resource retention over 50 controlled cycles still need measurement.

The user found that wildcard rules with a pasted HTTP(S) prefix could miss the intended website. Live verification of the normalization and modern Intentional Override remains outstanding, along with untested schedules, allowances, the full native-lock matrix, accessibility, AC-to-battery continuity, and end-to-end compatibility with both official extensions.

## Required scheduled Slint validation

The GitHub-hosted Windows runner in run [50540593023](https://github.com/Enderitos/Focuser-edited/actions/runs/50540593023) had an elevated shell in the scheduled owner's interactive session. An elevated shell cannot supply the required unelevated child token. A hosted result of **BLOCKED** leaves scheduled launch validation outstanding.

Before approving a watchdog Slint build for packaging, record a passing strict run for the exact source SHA on isolated Windows with Defender enabled. Sign in as an administrator with an unelevated Explorer shell, then run the test from an elevated PowerShell session with the Windows Rust toolchain configured.

```powershell
./crates/focuser-ui/nsis/slint-scheduled.test.ps1
```

The scheduled test must authenticate the unelevated child, show its Websites window, and observe a normal close. Keep the source SHA and the test output as approval evidence.

### Initial recovery enrollment

Machine setup requests the verified startup task immediately when both startup and recovery are enabled. A cold launch of the installed executable from Explorer requests Administrator consent under the same condition. Accept consent using the signed-in user's account to start the resident. Existing-instance activation remains prompt-free. The Slint window process still runs unelevated.

Check enrollment before testing recovery. The scheduled task's successful last result confirms that its checker ran. The recovery panel's status and the listener PID help confirm which resident is enrolled.

### Identify the resident when checking recovery

With Slint open, the resident and the window child both use `focuser-ui.exe`. Task Manager's Processes tab can act on the visible window. To test recovery from an unexpected resident exit on an isolated test machine, record the PID that owns the `127.0.0.1:17549` listener and use that PID in Task Manager's Details tab. Verify that a new resident PID owns the listener after the watchdog runs. Closing or ending just the child should leave the original resident PID listening.

### Personal-validation exception

Experimental packaging of `d2e79f8e4075701cc4c1500fb05135f18706d5d2` is approved for personal Windows testing only. [Hosted Slint CI](https://github.com/Enderitos/Focuser-edited/actions/runs/50600370963) reported scheduled-launch runtime validation as **BLOCKED** because its interactive shell was elevated. [Hosted native tray CI](https://github.com/Enderitos/Focuser-edited/actions/runs/50600370947) passed.

Pending manual Windows testing will substitute for the strict automated scheduled-launch test at this milestone. Record the result for this exact source on isolated Windows with Defender enabled and an unelevated interactive shell. Check that the scheduled owner opens modern Websites in an unelevated child and that the window closes normally. This exception applies only to this source and personal validation.

## Stage 1 native installer

Mandatory personal Windows live validation passed for application source
[cd8c7e794ae2a1ed952ded1ce65d3096651ce20f](https://github.com/Enderitos/Focuser-edited/commit/cd8c7e794ae2a1ed952ded1ce65d3096651ce20f).
The user confirmed that in-place upgrades and automatic authorized maintenance shutdown passed.

### Older installations and upgrade recovery

Automatic upgrade shutdown requires the resident's protected upgrade protocol. Builds `72e4af8` and `751e331` require a manual first upgrade if the verified system PowerShell image path differs only in case. Earlier installations without protected upgrade support also require a manual first upgrade.

If setup prompts for tray **Quit**, let setup finish restoring the prior installation. Wait for active protection to expire or unlock it through Focuser. Use **Quit** from the tray, then rerun setup as administrator from the original installation account.

On isolated Windows with Defender enabled, verify the manual path under an active lock and a compatible automatic upgrade with protection active. Verify that the watchdog restarts the resident if setup exits after protected shutdown and before task suspension. If setup stops after suspending the tasks, rerun it to recover the journal. Verify that an authorized tray **Quit** leaves Focuser stopped.

## Stage 2 native installer

The user reported that source [62ced117](https://github.com/Enderitos/Focuser-edited/commit/62ced117469b50c6fc5ba61f2a64fd75f84ae2ab)
installed successfully on Windows, but **Open Focuser** showed the finish-page launch warning.
The Start Menu shortcut opened Focuser, the tray opened the modern Slint UI, and website blocking worked.
The finish page discarded its helper's diagnostic when it closed the progress page, so the exact Windows error from this run is unavailable.
The revised completion path uses the Start Menu launch's verified resident activation request and displays helper errors.
The user confirmed that Stage 2 application source
[0548de954402493bd46efb468099109255d904ff](https://github.com/Enderitos/Focuser-edited/commit/0548de954402493bd46efb468099109255d904ff)
passed personal Windows live validation.

## Stage 3 native uninstaller

The user confirmed that application source
[f7cb41d58cb99b0a82284d68871fc534d1d2404e](https://github.com/Enderitos/Focuser-edited/commit/f7cb41d58cb99b0a82284d68871fc534d1d2404e)
passed personal Windows live validation. The in-place upgrade succeeded, the Focuser
icon appeared in Windows Installed apps, and the modern uninstaller completed
successfully. Application data remained intact with the removal option unchecked.

Explicit application-data deletion passed [automated Windows testing](https://github.com/Enderitos/Focuser-edited/actions/runs/50643619429)
and still awaits live validation. [Hosted Slint CI](https://github.com/Enderitos/Focuser-edited/actions/runs/50645195455)
passed with strict scheduled-launch validation blocked by the elevated interactive shell.

All three installer modernization stages are complete for personal daily use.

The confirmation page keeps application data by default. Unattended removal uses
`uninstall.exe /S`. To also remove application data for the installation account, use
`uninstall.exe /S /REMOVEAPPDATA=1` in that account's interactive Windows session.
The command requires administrator privileges and returns a nonzero exit code if
removal cannot complete.

## Consolidated Slint memory benchmark

User-reported live Windows x64 measurements for the personal consolidated build. Application source `fdda47de4d8eede96d3646ba275e3d8faad44939`. Packaging run `51928013104`, artifact `17904556047`. Values and units below are as reported. The private-memory counter definition, Windows build, rule and allowance workload, display DPI and exact sample spacing were not supplied.

| Stage | Working set (MB) | Private memory (MB) |
|---|---:|---:|
| Windows restart | 6.78 | 4.31 |
| Settled background | 6.32 | 4.19 |
| Websites window open | 73.37 | 24.12 |
| Immediately after closing | 9.25 | 4.24 |
| After 10 open/close cycles | 8.98 | 4.62 |
| After 10 minutes of active browsing | 21.27 | 4.66 |

With Websites open, the resident measured **9.40 MB working set / 4.40 MB private**, and the Slint child measured **63.97 MB working set / 19.72 MB private**. Only the resident remained after browsing. Its cumulative CPU rose from 1.640625 to 6.1875 seconds over approximately ten minutes, with a 0.04 MB private-memory increase. The ten-cycle test passed. The fifty-cycle test was intentionally omitted.

Calculated from the samples, browsing added 12.29 MB of resident working set relative to the ten-cycle checkpoint, while using about 0.76% of one logical CPU on average over the approximate interval. These samples provide no significant evidence of a leak. Page ownership and the causes of the working-set change require live profiling. [Source review, candidate ranking and profiling plan](native-slint-memory-investigation.md)

Stage 4A is approved for resident profiling only. Use the [two-snapshot VMMap procedure](native-slint-memory-investigation.md#stage-4a--two-resident-vmmap-snapshots) with the existing installation.

### Stage 4A VMMap result

User-reported measurements from the installed consolidated Windows build, same resident PID `5708`. Values are KiB.

| VMMap metric | Before browsing | After browsing | Change |
|---|---:|---:|---:|
| Total working set | 24,840 | 23,668 | −1,172 |
| Private working set | 2,468 | 2,704 | +236 |
| Shareable working set | 22,372 | 20,964 | −1,408 |
| Private bytes | 4,796 | 5,560 | +764 |
| Image working set | 22,564 | 21,164 | −1,400 |
| Heap working set | 1,032 | 1,304 | +272 |
| Private heap commit | 1,760 | 2,520 | +760 |
| Stack commit | 212 | 212 | 0 |
| Total committed | 117,040 | 117,804 | +764 |

The final working set was predominantly shareable and image-backed. Private heap commit accounted for 760 of the 764 KiB increase in private bytes. The two snapshots provide no significant evidence of a leak. [Stage 4A interpretation](native-slint-memory-investigation.md#stage-4a-result)

Stage 4B allocation measurements and regression commands are recorded in the [HTTP wire investigation](native-slint-memory-investigation.md#stage-4b-http-allocation-benchmark). The laboratory allocation results do not establish a reduction in live Windows working set.

### Stage 4B live benchmark

User-reported, personal Windows x64 measurements in MiB. Previous build `fdda47de4d8eede96d3646ba275e3d8faad44939` → consolidated Stage 4B build `eba8a07e272d3ac996d95fd783c8e1487592118d`. The earlier values are reproduced as supplied for this comparison. The exact private-memory counter and per-sample conditions were not supplied.

| Test | Working set (MiB) | Private memory (MiB) |
|---|---:|---:|
| Fresh startup | 6.78 → 12.30 | 4.31 → 4.28 |
| Settled idle | 6.32 → 6.34 | 4.19 → 4.18 |
| Websites open (combined) | 73.37 → 71.95 | 24.12 → 23.50 |
| Immediately closed | 9.25 → 8.35 | 4.24 → 4.19 |
| 10 open/close cycles | 8.98 → 9.39 | 4.62 → 4.67 |
| 10-minute browsing | 21.27 → 21.88 | 4.66 → 4.68 |

With Websites open, the Stage 4B UI child measured **63.51 MiB working set and 19.19 MiB reported private memory**. Active browsing CPU time fell from **4.547 to 2.266 seconds** in the observed runs. Browser activity and system conditions were not controlled, so the comparison does not establish a causal effect or guarantee a repeatable improvement. The fresh-start working-set sample was higher while reported private memory and settled idle were nearly flat. The snapshots do not identify the pages responsible for the startup difference.

Stage 4B is functionally validated through the personal checks below. Further resident optimization is deferred pending new evidence. [Stage 5A UI profiling](native-slint-startup-profiling.md)

## Consolidated personal candidate and challenge follow-up

Personal live testing of source `eba8a07e272d3ac996d95fd783c8e1487592118d` passed installation without Defender alerts, settings and list retention, native lock retention, official Chrome and Firefox extension connection and blocking, rule updates, reconnection, and Intentional Override and expiry. The operator confirmed that the settings answer field expanded while the actual challenge field stayed on one line and clipped long text.

The challenge follow-up uses the adaptive Slint field and the classic Win32 edit with native wrapping and scrolling. The challenge retains its existing paste restrictions.

Live checks remain pending for the changed candidate. Verify the exact-source strict scheduled-runtime pass with Defender enabled before changing the packaging approval pins. Once a personal installer is approved and verified, use this checklist.

1. In Chrome and Firefox, confirm the unmodified official extension connects. For each browser, check an allowed site and ordinary blocking, update a rule and observe the browser applying it, then restart the browser and verify reconnection and enforcement.
2. In both browsers, start an Intentional Override for a test site. Verify the correct answer, temporary access, expiry and blocking again. Check that active locks still guard edits.
3. In the actual Override challenge, type a short answer, extend it to two rows, and scroll through text beyond two rows. Resize narrower and wider, then delete text until the field collapses. Check focus, caret and selection throughout. Confirm paste remains blocked in the challenge and available in Override settings. Validate the saved answer with different casing, the same internal spacing, and an incorrect answer. Repeat in classic Win32 if available.
4. Keep the UI closed for the settled and ten-minute browsing samples. Record resident working set and private memory with the same counters as the benchmark, then record the resident and Slint child separately with Websites open, and sample the resident again after normal close.

## Stage 5A live UI profiling

The operator observed about **5 s cold** and **1.5 s warm** opening latency. For Slint child PID `12936`, initial → settled working set was **51,640 → 49,524 KiB**, private working set was **13,148 → 13,112 KiB**, and private bytes were **19,096 → 19,104 KiB**. The settled working set was **73.5% shareable**. The full VMMap table includes image, heap, private data and stack breakdowns. Prioritize startup latency. Phase attribution remains pending. [Stage 5A live profiling](native-slint-startup-profiling.md#stage-5a-live-windows-result)

## Stage 5D personal validation and resource benchmark

**Closed.** The operator reported all six personal installation regression checks passed on the attested Windows x64 installer for source `7a02ebf636830e1365aaf00f288adce54f5177a5`. [Installer provenance](https://github.com/Enderitos/Focuser-edited/actions/runs/52091654607)

1. **PASS** Upgrade installation with Defender enabled.
2. **PASS** Settings, lists, and native locks preserved.
3. **PASS** Unmodified official Chrome and Firefox extensions connected, enforced ordinary blocking, applied rule updates, and reconnected.
4. **PASS** Intentional Override granted temporary access and restored blocking on expiry.
5. **PASS** The actual challenge answer field wrapped, scrolled, and retained its paste restriction.
6. **PASS** Production startup on battery and across the AC-to-battery transition.

### Resource measurements

Stage 4B values retain their original MiB units. Stage 5D memory values retain the operator's MB label. Each memory pair is working set / reported private memory. CPU is cumulative process time in seconds. Stage 5D resident PID was `5596`, and open-window child PID was `9648`.

| Sample | Stage 4B (MiB) | Stage 5D (MB) | Stage 5D CPU (s) |
|---|---:|---:|---:|
| Resident fresh startup | 12.30 / 4.28 | 5.79 / 4.22 | 0.296875 |
| Resident settled idle | 6.34 / 4.18 | Missing (60-second sample) | Missing |
| Websites open, resident | — | 8.76 / 4.66 | 1.953125 |
| Websites open, child | 63.51 / 19.19 | 51.86 / 19.11 | 0.578125 |
| Websites open, combined | 71.95 / 23.50 | 60.62 / 23.77 | — |
| Resident immediately after close | 8.35 / 4.19 | 8.20 / 4.55 | 2.203125 |
| Resident after 10 open-close cycles | 9.39 / 4.67 | 8.73 / 4.56 | 2.71875 |
| Resident before browsing | — | 8.54 / 4.60 | 2.859375 |
| Resident after browsing | 21.88 / 4.68 | 6.12 / 4.65 | 5.453125 |

Stage 5D browsing ran from 12:20:33 to 12:32:06 (693 seconds) and added 2.59375 CPU seconds. The historical Stage 4B browsing session lasted about 10 minutes and added 2.266 CPU seconds. Stage 5D recorded lower working-set figures with Websites open and after browsing, while reported private-memory figures were broadly similar. Units, private-memory counter definitions, browser workload, sampling, and OS caching were not controlled across sessions. These snapshots support a descriptive comparison only. The 60-second idle sample was never recorded.

Stage 5D closes the performance optimization phase. Official Chrome and Firefox extension compatibility remains required, and the personal-testing distribution hold remains in effect. [Timing comparison](native-slint-startup-profiling.md#stage-5d-live-comparison-and-closeout)

## Distribution hold

Zen Browser blocked the GitHub Actions ZIP from commit `c8e5494` twice with a malware download warning. Windows Defender showed no new detection in the reported test. The browser's underlying reason and any specific flagged payload remain unresolved. The investigation is paused and that artifact remains on hold.

- Artifact ID `16624071427` from run `48990878872`
- ZIP SHA-256 `08bf8344002948d8efdf4ffa4e7d3d6eb7fea2c38efea43172544e5d23899e1d`
- Installer SHA-256 `529a79565b5b77effdfd01a16456997de1f380d9e55ac000ca8558dac583ed67`

The website-management milestone is a separate functional change. Its package is for isolated validation with Defender enabled. The earlier download warning remains unresolved.

### Reproduce the Slint release binaries from clean source

On isolated Windows x64 with Defender enabled and the MSVC build tools installed, check out the exact source SHA in a fresh clone. From the repository root, run the following in PowerShell with Python 3.11+ available.

```powershell
rustup toolchain install 1.100.1-x86_64-pc-windows-msvc --profile minimal
$env:RUSTUP_TOOLCHAIN = '1.100.1-x86_64-pc-windows-msvc'
$env:CARGO_TARGET_DIR = Join-Path $env:TEMP ([guid]::NewGuid().ToString())
python .github/scripts/slint_payload.py build
if ($LASTEXITCODE -ne 0) { throw 'Clean build failed' }
Get-FileHash "$env:CARGO_TARGET_DIR/x86_64-pc-windows-msvc/release/focuser-*.exe"
```

Compare the three SHA-256 values with the manifest from the attested CI archive. Record the runner image, MSVC and SDK versions when investigating differences. This procedure builds binaries only. Installer packaging requires the approved source and CI runs, including a verified Slint payload from the selected attempt. Rerun all Slint jobs together when a new attempt needs a payload. The distribution hold continues to apply.
