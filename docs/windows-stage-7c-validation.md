# Stage 7C consolidated validation

Application candidate `bab536ea874cea632512fa9a38f31ead39f528a7`. The strict build is pinned to that checkout. Its separate workflow revision is `4ddc03ccfd1d3e4ff8d01cbf9a1da08da3aff876`. [Strict runtime build](https://github.com/Enderitos/Focuser-edited/actions/runs/52227553052)

## Regression evidence

The application code and build inputs at the candidate match `c563a954dd7f8e7ddaf2154e768b428f6d9f8481`. The sole intervening change is the Stage 7B report. Its Windows run passed dependency checks, 161 Slint/backend tests (6 ignored, 1 filtered), all 106 shared command tests, and classic native platform and installer guard tests. Stage 7C reuses that evidence. [Windows CI](https://github.com/Enderitos/Focuser-edited/actions/runs/52225507042)

| Area | Automated evidence | Remaining personal Windows check |
|---|---|---|
| Navigation, Dashboard fallback and lazy loading | Persistence, invalid values, explicit navigation precedence, lazy Website rules and model identity tests | Reopen the tray window on the last page, then verify the saved page survives a full app relaunch |
| Rename and destructive actions | Inline validation and cancellation, locked lists, hold timing, cancellation and key repeat, delete/remove and reset confirmation behavior | Enter/Escape in the editor, pointer leave and focus loss during a hold. Use disposable list and allowance data |
| Native protection, Intentional Override and Mindful Unlock | Command authorization and the existing Slint challenge, paste restriction, timers and unlock tests | Confirm a locked edit is denied, an eligible temporary override expires back to blocking, and the Mindful Unlock prompt remains usable |
| Accent, glass, sliding pills, toggle stretch, confetti and reduced motion | Palette and event mapping tests, offscreen repaint and lifecycle assertions, authorization gating, compact render and answer menu checks | Change Windows accent and animation settings with the UI open. Use Tab, Enter and Space, switch tabs quickly, resize and move between DPI settings. Confirm toggling on celebrates once and disabling does not |
| Official Chrome and Firefox | Store extensions, native messaging and HTTP code are unchanged from Stage 6E. Stage 5D previously verified both store extensions live | Record each installed store version and run ordinary block, rule update/reconnect and changed Intentional Override behavior separately in both browsers on the candidate |

Standard Slint context menus retain their accepted built-in styling. The dedicated strict executable exercises scheduled owner/child launch, authentication, privilege separation and normal shutdown. It does not provide the production installer or browser smoke fixture.

## Performance and resource review

Stage 7A/7B left the resident launcher, enforcement and renderer dependency paths alone. Native appearance subscriptions are attached by the temporary Slint windows, use weak callbacks and unregister on window destruction. Toggle and selection interpolation settle with the property change. Confetti allocates its 24-item subtree and 25 ms timer only during a burst. Closing the window cancels it and drops the window. Existing page refresh/status timers are visibility gated and predate this work. The motion regression verifies that the effects leave no pending Slint timers after cleanup. The source review and offscreen tests cover ownership and idle timer behavior. A Windows trace is still needed to measure actual idle redraws and CPU, and the operator reported normal process release in the strict test below.

Use the same PC, Windows build, power plan, Defender state, DPI, Websites page, rules/data, browser workload, and sampling method for a comparison. After a clean start on AC, record one first and two warm Website opens, closing and confirming the child PID exits before each repeat. Use `FOCUSER_SLINT_STARTUP_TIMING=1` and capture the existing `FocuserStartup` markers with DebugView for each sample. Compute request-to-event-loop-after-first-redraw using the matching owner/child PIDs. Report individual samples and mean. Turn diagnostics off and measure resident/child working sets separately and together after the Websites view settles, then resident working set and private memory (record the counter and units) after a comparable 693-second browsing session. Take a short idle trace with the window open and after closing. Check for a quiet render path and child PID exit, allowing the existing gated status refreshes.

Stage 5D reference observations were **6.12 MB** resident working set and **4.65 MB** resident private memory after browsing, **60.62 MB** combined working set with Websites open, and **404.9 ms** mean redraw proxy. These are historical snapshots, not controlled guarantees. The proxy is not presentation time. Run the full production UI/browser benchmark after approved packaging with an authorized candidate install and matching workload. [Stage 5D memory](native-win32-validation.md#stage-5d-personal-validation-and-resource-benchmark) · [Stage 5D timing](native-slint-startup-profiling.md#stage-5d-live-comparison-and-closeout)

## Packaging gate

Stage 6E's paired signer/workflow pins, exact ZIP and NSIS inventories, authenticated payload and executable hashes, and staged-file verification are unchanged. Local payload and inventory verifier suites passed 9 and 6 tests respectively. Production payload attestation and installer generation are separate from the strict test ZIP. Packaging requires a successful exact-source strict transcript and the user's explicit approval. Personal testing was subsequently approved. Public release remains outside that approval. Sleep, hibernation, clock changes, crash recovery and battery startup remain pending for Stage 8. [Stage 6E gates](windows-stage-6e-packaging.md)

## Strict runtime handoff

- [Original ZIP](https://github.com/Enderitos/Focuser-edited/actions/runs/52227553052/artifacts/18022468619), run `52227553052`, attempt `1`, artifact `18022468619`. GitHub lists expiration on January 11, 2027 at 05:04:53 UTC.
- ZIP SHA-256 `c68efd224616c9b7532434b8883a52f0f3fc004b6fbaedf840c4a0b0c76c673e`.
- Test executable SHA-256 `a6e453c93cba34aede6dfce08e8902a57a28b728394f1fd0786458cafd52936a`.
- GitHub-hosted provenance passed for the pinned signer workflow, immutable archive and invocation. A separate read-only check also verified the exact two-file ZIP inventory, build command, source SHA, lockfile, toolchain and executable bytes. [Archive verification](https://github.com/Enderitos/Focuser-edited/actions/runs/52229236162)
- The raw archive download is restricted from the Cloud workspace. Use the original GitHub download. The [two-block PowerShell procedure](windows-stage-7c-strict-run.md) is ready for verification. The elevated block inlines the Stage 6D checks as interactive commands and verifies the protected ACLs. The operator must review it against the pinned reference and follow local policy. The operator subsequently reported a pass and approved one personal test installer, as recorded below.

## Personal strict runtime result

The operator reported **PASS** on December 28, 2026 for candidate `bab536ea874cea632512fa9a38f31ead39f528a7`, strict run `52227553052`, artifact `18022468619`. The report confirms protected staging and executable integrity, task owner, group and effective DACL, harmless Task Scheduler AI flag normalization, fresh execution, an elevated owner and authenticated unelevated child, normal window closure, successful IPC and child termination, task result zero with no running instances, temporary task and staging cleanup, and Defender enabled with no new or updated detections. This records the operator's report. An independently reviewed transcript was not supplied.

The operator approved one personal Stage 7C test installer for this exact source. The operator subsequently confirmed successful Firefox download, clean Defender scans of the Stage 6E ZIP and installer, and installation without warnings. The original warning’s cause remains undetermined.

## Approved personal installer

The operator confirmed the Stage 6E Firefox download blocker resolved for personal testing and approved one Stage 7C installer. The original warning's cause remains undetermined.

- Application source `bab536ea874cea632512fa9a38f31ead39f528a7`. The operator reported the exact-source strict runtime pass above.
- [Production payload](https://github.com/Enderitos/Focuser-edited/actions/runs/52266983550/artifacts/18038094121), run `52266983550`, attempt 1, workflow revision `0cabfda337965efa96cec8c95703a961de09505a`. ZIP SHA-256 `b5c6e385eb9349ca5060deac6456cd263be6555d1e4f3c3b2f27933e7940c5a1`. Its build, test, provenance attestation and published-payload verification passed.
- [Exact-source native checks](https://github.com/Enderitos/Focuser-edited/actions/runs/52267126212) passed compile and uninstall jobs. Workflow revision `c31581703d70227c33a1a339ca59fe8e017ba206` pins the application checkout to the source above.
- [Personal installer ZIP](https://github.com/Enderitos/Focuser-edited/actions/runs/52269852493/artifacts/18038712661), run `52269852493`, attempt 1, workflow revision `96314e7f84495ebdfc2b20cf8ecd52617aa62bb5`. ZIP SHA-256 `87897dfb9e7c96958595923f3f871018d4de77d9e1e43fb8e66041cd49ab4869`. Installer SHA-256 `cea8a4eefd2d11cd9fe246eb3266adae0e23b18171bbdb3ce3f35158a3c4135a`.
- The installer workflow verified the payload's paired signer/workflow pins and authenticated binaries, exact NSIS inventories and embedded hashes, the installer and evidence attestations, and the published ZIP digest and inventory. This is hosted static verification. The Stage 7C installer has not been personally installed or Defender-scanned. Keep Defender enabled and stop on any detection.
