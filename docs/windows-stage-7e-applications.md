# Stage 7E.2 native Applications

Base is 834c859c8c6cd13298ff33e8336afbd41eb0a030. Branch is codex/stage-7e-native-applications.

Applications is restored after Websites with the existing app-window icon and remembered navigation. The approved sidebar and glass material are reused. The page provides a block-list selector, local rule/discovery search, manual name/path/title rules, native executable Browse, rule icons, hold removal and confirmed hold clearing of unprotected application rules. Existing list schedules are reached from the page. Allowances and lock interfaces remain in their existing native pages.

ApplicationRules is a read-only, selected-list IPC request. Lightweight list snapshots continue to omit application rule collections. Mutations use AddAppRule, RemoveAppRule and ClearAllApps, preserving backend authorization and protected-list behavior. There is no database migration or change to matching, enforcement, allowance identity, schedule precedence or foreground sampling.

Browse uses the existing Win32 picker helper, now with an executable filter. Discovery and uncached icon extraction are invoked by the temporary UI callbacks. The production Slint child entry already rejects elevation. No selected file or discovered executable is launched. New icon loading uses a 64-entry UI cache and the existing pixel extraction pipeline, avoiding GetAppIcons through the elevated owner. Rule models reuse VecModel and update by row identity.

## Limits and performance

Discovery is a bounded scan of Program Files, Program Files (x86) and LocalAppData/Programs, with at most 256 results, 4096 examined entries, depth 3 and a 150 ms cooperative elapsed-time limit. It excludes symlinks/reparse points. This is an incomplete catalogue of executable files in standard install locations. It can include helper programs and miss installed applications. Browse/manual entry cover other locations.

Discovery runs synchronously on explicit Refresh. It has no pending worker result to apply after navigation or closure and introduces no threads, timers, polling or process enumeration. Individual filesystem calls can exceed the cooperative budget on slow storage. Live Windows responsiveness remains to be checked. Local search does not rescan disk.

Only the first 64 distinct visible name/path targets get icon lookups per window. Missing icons remain blank. Window-title and legacy BundleId rules are not passed to icon extraction. Underlying Windows icon resolution maintains its existing per-process lookup state, released with the temporary process. All UI state is dropped on process exit.

The UI explains matching and allowance limitations. Browse defaults to name matching unless full-path mode is selected. It admits exe files, excluding the legacy script-picker ambiguity. No BundleId creation, per-rule toggle, application Intentional Override or general usage monitor is added.

## Validation and live review

Focused additions exercise matching-mode input, bounded harmless executable discovery fixtures, filtered selection, model reuse, navigation persistence and selected-list IPC retrieval with missing-list rejection. Existing suites cover name/path/title matching, protected mutations, schedule/allowance policy and pointer/keyboard hold controls.

Software-rendered screenshots use explicit fixture rules and show multiple accents over light/dark desktop backdrops. They are not live Windows icon or enforcement evidence. Live review must cover real executable icons, Browse cancellation, slow-storage discovery, keyboard traversal, narrow windows/DPI, schedule and daily/shared allowance behavior with harmless isolated applications, UI close/resource release, and official Chrome/Firefox extension compatibility.

No process-launch, authenticated-child identity, privilege elevation, scheduled task, installer, watchdog or enforcement code changed. Strict scheduled-owner runtime validation does not need repetition solely for these changes. Stage 7C runtime evidence remains historical evidence for its own source. Stage 7E.3 must verify the final consolidated diff before packaging and repeat runtime validation if launch or security boundaries change.

Windows run 52320818386 passed on fd6d7ab5639945f896db3b789aeab049045fcea9. Slint/backend reported 167 passing tests, 6 ignored and 1 filtered, with the isolated tray subprocess passing separately. Shared authorization reported 106 passing tests. Classic native and installer guards passed. The new Applications tests and IPC retrieval assertions passed on Windows. Four software-renderer visual tests passed locally. Privileged live enforcement fixtures and real executable icons remain pending Windows operator validation.
