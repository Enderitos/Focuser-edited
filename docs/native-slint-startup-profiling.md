# Stage 5A · Native Slint startup and responsiveness

This is a source investigation. The installed Stage 4B benchmark is for `eba8a07e272d3ac996d95fd783c8e1487592118d`. The source review also includes the Intentional Override challenge correction through `abe35e18b18b7b0f8994f1654d580c0e43b5f348`. Its live validation remains separate. The Stage 5A Windows measurements are recorded below. [Live Stage 4B benchmark](native-win32-validation.md#stage-4b-live-benchmark)

## Stage 5A live Windows result

The operator observed approximately **5 s cold** and **1.5 s warm** from the open action. These are approximate UI observations. They do not separate process launch, initialization, IPC, model construction or rendering. Both VMMap snapshots were from the same Slint child, PID `12936`.

| VMMap metric (KiB) | Initial | Settled | Change |
|---|---:|---:|---:|
| Total working set | 51,640 | 49,524 | −2,116 |
| Private working set | 13,148 | 13,112 | −36 |
| Shareable working set | 38,492 | 36,412 | −2,080 |
| Shared working set | 35,924 | 33,808 | −2,116 |
| Private bytes | 19,096 | 19,104 | +8 |
| Total committed | 214,076 | 214,084 | +8 |
| Image working set | 39,220 | 37,140 | −2,080 |
| Heap working set | 6,276 | 6,248 | −28 |
| Private heap commit | 6,768 | 6,780 | +12 |
| Private data working set | 4,304 | 4,300 | −4 |
| Private data commit | 7,992 | 7,992 | 0 |
| Stack commit | 608 | 604 | −4 |

About **73.5%** of the settled working set was shareable, including **33,808 KiB** actually shared. Image and shareability are overlapping classifications. Private working set and private bytes stayed essentially flat. The captures do not separate the pixel buffer from other private allocations, and the committed total is a different counter from resident memory. Prioritize startup latency. The data does not justify aggressive RAM reduction or identify a dominant startup phase.

## From the open request to the first usable frame

| Phase | What runs | What could account for time |
|---|---|---|
| Request and launch | The tray passes a Websites request to the window worker. A live worker accepts an open request without launching a duplicate. Otherwise a worker and its Tokio runtime create a protected named pipe and launch the installed executable as the unelevated desktop child. The child dispatches before resident initialization. | Worker/runtime creation, process and DLL page faults, desktop-token launch and job setup. The tray queues this work. Measure it separately from child UI-thread time. [Tray dispatch](../crates/focuser-ui/src/platform/tray.rs#L357) · [Parent worker and child launch](../crates/focuser-ui/src/platform/slint_process.rs#L91) · [Child entry](../crates/focuser-ui/src/main.rs#L112) |
| Backend and readiness | The child selects Winit and the software renderer and enters the event loop. Its broker authenticates the resident's identity, executable and session, then sends readiness. The parent sends the first open message. | Runtime bring-up, handoff and queue delays. The readiness byte precedes window construction and cannot establish that the first frame is usable. [Readiness checks](../crates/focuser-ui/src/platform/slint_process.rs#L191) · [Child setup and broker](../crates/focuser-ui/src/platform/slint_process.rs#L308) |
| Window construction and initial data | `WebsitesWindow::new` and `pages::bind` run on the UI thread before `show`. The successful ordinary Websites path reads **ListSnapshot with selected rules → PomodoroStatus → GetBlockingHealth** synchronously. The parent serializes replies; the child waits, decodes the frame and converts its JSON value to a typed reply. The view binds callbacks and models, publishes rule rows, and builds both original-order and status-sorted list rows. | Record each IPC's wait, dispatch and decode separately. A large selected list can cost time in projection, JSON and row construction even though its visible rows use a ListView. Binding also parses the 32,772-byte embedded starter catalog (13 entries, 1,207 domains and 35 wildcards in this checkout) and constructs labels, descriptions and preset models. The catalog size alone gives little reason to prioritize it. [Window construction](../crates/focuser-ui/src/platform/slint_websites.rs#L139) · [Startup reads](../crates/focuser-ui/src/platform/slint_pages.rs#L780) · [Reply framing](../crates/focuser-ui/src/platform/slint_process.rs#L446) · [Starter catalog loader](../crates/focuser-ui/src/platform/slint_commands.rs#L239) |
| Show, layout and presentation | The window is shown, the backdrop is applied when supported, its bounds are fitted to the monitor work area, and focus is requested. Slint lays out and renders the initial view; Winit and Softbuffer present the damaged area on Windows. | Font registration, first text layout and rasterization, image decode/rasterization, initial surface allocation and paint. A first show followed by a size or backdrop change could add work; measure redraws before assigning a cost. `show()` returning and the HWND becoming visible are earlier milestones than a usable frame. [Show and initial sizing](../crates/focuser-ui/src/platform/slint_websites.rs#L63) · [Backdrop and effects checks](../crates/focuser-ui/src/platform/slint_acrylic.rs) · [Winit software renderer](https://docs.rs/crate/i-slint-backend-winit/1.19.1/source/renderer/sw.rs) |

**Two backend reads deserve separate attribution.** `PomodoroStatus` queries SQLite for an active session and, if present, reads its list name. `GetBlockingHealth` probes append access to the hosts file without writing and reduces a compiled extension ruleset to an extension-needed boolean. That compilation can evaluate activity and shared-allowance state, construct rule collections, sort and deduplicate them, and compute a version hash. Both commands enter through the engine lock. This makes the health read a concrete potential cost for large active rule sets and a potential source of contention. There is no timing evidence that it dominates startup. Preserve warning accuracy, lock state and the official extension rules path. [Command locking and health read](../crates/focuser-app/src/execute.rs#L30) · [Health implementation](../crates/focuser-app/src/execute.rs#L692) · [Rule compiler](../crates/focuser-core/src/engine.rs#L183) · [Pomodoro status](../crates/focuser-core/src/pomodoro.rs#L323) · [Hosts access probe](../crates/focuser-ui/src/blocker.rs#L289)

## Memory attribution and interaction costs

**Measured.** With Websites open, the installed Stage 4B child used **63.51 MiB working set** and **19.19 MiB reported private memory**. The reported private counter is unspecified. Subtracting it from working set cannot establish shareable working set. Stage 4A located resident memory in mostly shareable image pages during browsing. That resident measurement does not identify the corresponding child pages.

| Category | Established from source or earlier evidence | Windows evidence still needed |
|---|---|---|
| Images and mapped files | The two processes run the same image. Some clean EXE and DLL pages can be shared even when counted in both working sets. The earlier installer inspection found substantial code and read-only sections plus Windows rendering, font and accessibility imports. Section sizes and imports establish neither residency nor actual sharing. | Compare the child's Image and Mapped File rows, including Private WS, Shareable WS and Shared WS. Windows compositor resources outside the child are a separate cost. |
| Heap, private data and stacks | The child holds a typed rule snapshot and view models, reply buffers can coexist transiently with decoded JSON, and backend/runtime threads have stacks. The embedded Inter font is about 0.84 MiB on disk. Registering it and laying out text involves font data, fallback, shaping and glyph resources with workload-dependent sizes. Icons are mostly SVG. Asset file sizes cannot account for live cache sizes. | Compare Heap, Private Data, Stack and any Shareable rows with both resident pages and commit. Focus later allocation tracing on the category that grows. A VMMap category or mapping does not identify the allocating call. [UI font import](../crates/focuser-ui/native-ui/websites.slint#L3) · [Embedded resources](../crates/focuser-ui/build.rs#L10) |
| Software surface | The locked Softbuffer 0.4.8 Win32 backend keeps one 32-bit GDI DIB per surface at the current physical client size. Same-size requests reuse it. Actual dimension changes create a replacement before dropping the old buffer, so a resize may briefly overlap allocations. After presentation, buffer age allows the existing partial repaint path. At the 1220×800 preferred logical size, one buffer is about **3.72 / 5.82 / 8.38 / 14.89 MiB** at **100 / 125 / 150 / 200%** scaling, assuming the window reaches that size and using four bytes per physical pixel. | Capture window dimensions or at least DPI and window state. A same-page, same-PID resize pair can test whether growth tracks pixel area. The estimates exclude other windows, compositor surfaces and allocator overhead. Do not assume the DIB appears under Heap. [Window dimensions](../crates/focuser-ui/native-ui/websites.slint#L259) · [Softbuffer Win32 source](https://docs.rs/crate/softbuffer/0.4.8/source/src/backends/win32.rs) |
| Retention | Normal close drops the Websites view and its models. With no other Slint window open, the event loop exits and Windows reclaims the child. A warm reopen after exit still launches a new process, but it can benefit from warm OS pages. Focusing a visible window is a separate path. | Check child exit, and compare settled Websites against the same PID after navigation and return. Growth during a session can reflect live models, renderer or font caches, or allocator capacity. Even repeatable retained commit while the child is open does not prove a leak. [Normal close and reopen](../crates/focuser-ui/src/platform/slint_websites.rs#L139) · [Exit when all windows close](../crates/focuser-ui/src/platform/slint_websites.rs#L278) |

### Navigation, scrolling and resizing

- **Stage 3A–3C already covers the main obvious redundancies.** Stage 3A transfers metadata for all lists but rules only for the selection. Stage 3B keeps model handles and updates rows selectively, including the unchanged-rules fast path. Stage 3C visibility-gates Dashboard and Statistics work and coalesces near-duplicate focus refreshes. Dashboard, Schedule and Settings views are created conditionally. Allowances and schedule population are visibility-gated. Opening the initial view does not eagerly load Dashboard statistics or Settings. [Stage 3A](https://github.com/Enderitos/Focuser-edited/commit/79a8ff9) · [Stage 3B](https://github.com/Enderitos/Focuser-edited/commit/d740e17) · [Stage 3C](https://github.com/Enderitos/Focuser-edited/commit/89370d2) · [Conditional views](../crates/focuser-ui/native-ui/websites.slint#L640)
- **Navigation.** Websites and Block Lists can request a full refresh when moving between them. A list selection requests only the newly selected list's rules. The five-second Block Lists status refresh normally requests metadata, while Settings has sequential status, preference and browser requests on demand. After the initial IPC, profile each lagging page independently so that faster startup does not simply move the wait to the first click. [Navigation handlers](../crates/focuser-ui/native-ui/websites.slint#L599) · [List selection](../crates/focuser-ui/src/platform/slint_pages.rs#L858) · [Settings requests](../crates/focuser-ui/src/platform/slint_pages/settings.rs#L16)
- **Scrolling and filtering.** Rule and block-list views already use Slint ListView. The model still materializes matching rows, so a changed search scans all rules for the selected tab, lowercases candidate strings on a non-empty query, then synchronizes the resulting rows. Ordinary scrolling is a different workload involving visible row layout, glyphs and damaged-region painting. Do not replace virtualized views or optimize filtering based on a slow scroll alone. [Rules ListView](../crates/focuser-ui/native-ui/websites.slint#L895) · [Rule projection](../crates/focuser-ui/src/platform/slint_pages.rs#L958) · [Filter matching](../crates/focuser-ui/src/platform/slint_commands.rs#L203)
- **Resizing.** New physical dimensions can require layout, a fresh DIB and a repaint even with unchanged models. Moving to another DPI also changes text and surface size. Compare the first open, steady scrolling and drag resizing at a fixed DPI before investigating broader invalidation. [Winit software renderer](https://docs.rs/crate/i-slint-backend-winit/1.19.1/source/renderer/sw.rs)

## Minimal Windows profiling pass

Use the existing installed build, the same Windows user, display, rule selection and official extensions. Leave Defender enabled. Take timing samples before opening VMMap so inspection overhead stays out of the timing. You can use a stopwatch for coarse timings, or a phone video that shows the click and window response for frame-by-frame timing. No local build or installer is needed.

1. **Time the opens.** Use the same tray **Open Focuser** action each time. Capture the first open after sign-in if a normal restart is convenient and label it *first after sign-in*. Otherwise label it *first of this session*. Note the time from the click to the visible shell, if distinct, and to the populated Websites view. Check input responsiveness with a harmless focus or scroll action and note any separate stall. Close normally, confirm the child exits, then take three warm reopens with the same initial window size. Record their median and range. If desired, sample focusing an already open Websites window once and label it separately. These are observed UI milestones, not precise draw or input event timestamps.
2. **Take two VMMap snapshots of the child in one open.** Run the following in PowerShell while Websites is open. If Windows denies access to the listener query, use an elevated PowerShell window for the query. The listener identifies the resident. The child's command line identifies the matching owner even when Windows reports Explorer as its parent. The command displays the child's PID and counters without printing its pipe identifier.

   ```powershell
   $owners = @(Get-NetTCPConnection -State Listen -LocalAddress 127.0.0.1 -LocalPort 17549 -ErrorAction Stop |
       Select-Object -ExpandProperty OwningProcess -Unique)
   if ($owners.Count -ne 1) { throw 'Expected one Focuser listener. Check that the installed resident is running.' }
   $matchOwner = '(?:^|\s)--slint-child\s+\S+\s+{0}(?:\s|$)' -f $owners[0]
   $children = @(Get-CimInstance Win32_Process -Filter "Name = 'focuser-ui.exe'" |
       Where-Object { $_.CommandLine -match $matchOwner })
   if ($children.Count -ne 1) { throw 'Open Websites from the tray and try again.' }
   $childId = $children[0].ProcessId
   Get-Process -Id $childId | Select-Object Id, Path, WorkingSet64, PrivateMemorySize64
   ```

   In the VMMap copy used for Stage 4A, select that PID. Confirm the path is the installed Focuser executable. After Websites settles, refresh (**F5**) and save the summary screenshot or native snapshot. Visit **Dashboard → Statistics → Websites** without changing settings, then refresh and save the second snapshot from the same PID at the same window dimensions. For both captures report **Total, Image, Mapped File, Heap, Stack, Private Data**, and **Shareable** if shown. Include **Total WS, Private WS, Shareable WS, Shared WS** when available, **Committed**, and **Private**. Keep VMMap's units. Close all Focuser windows normally, then check that `Get-Process -Id $childId -ErrorAction SilentlyContinue` returns no process after a few seconds. [Microsoft VMMap](https://learn.microsoft.com/en-us/sysinternals/downloads/vmmap)
3. **Exercise the lagging interaction only.** Note whether Websites → Block Lists, Dashboard → Statistics, rule scrolling or a single narrower-to-wider drag actually stalls. Keep the same DPI and note Windows version, display scale, default or maximized state, approximate selected-list rule count, and any open modal or concurrent load. For a suspected buffer cost, take one extra snapshot at a substantially different size while showing the same page and list, recording physical client size if available. Keep this separate from the navigation pair.
4. **Use WPR only if the basic pass identifies a repeatable delay.** If `wpr.exe` is available, use elevated PowerShell for the trace. Leave any existing recording alone. If `wpr -profiles` lists `GeneralProfile`, capture one short reproduction, including one tray open and the one slow action. Note action order and approximate seconds from trace start.

   ```powershell
   wpr -status
   wpr -profiles
   wpr -start GeneralProfile -filemode
   # Reproduce the open and one slow interaction, then stop.
   $trace = Join-Path ([Environment]::GetFolderPath('MyDocuments')) 'Focuser-Stage5A.etl'
   wpr -stop $trace
   ```

   Analyze process and thread CPU, image loads, disk activity and hard faults where present. Compare the child UI thread with the resident worker and broker. A general trace can correlate activity and waits but may lack app symbols, exact IPC boundaries and a definitive first usable frame. Heap and VirtualAlloc tracing should be separate and conditional on the VMMap result. The manual timing and VMMap captures are sufficient to start if WPR or WPA is unavailable. Keep raw traces private since they can include paths and process activity. [Microsoft WPR options](https://learn.microsoft.com/en-us/windows-hardware/test/wpt/wpr-command-line-options)

## Ranked follow-up opportunities

Benefit and complexity below are estimates. Profile results should select one change, with the same saved state, display and control paths used before and after.

| Rank | Candidate, conditional on evidence | Expected benefit | Complexity | Risk and required regressions |
|---|---|---|---|---|
| 1 | If list projection or model publication dominates, defer the **status-sorted Block Lists presentation** until that page needs it. Keep whatever names, selection, badges and rules the visible view already needs. Consider starter-catalog work separately only if measured. | Small in ordinary profiles; can matter for unusually many lists. Lower first-open CPU and temporary allocations. | Low to medium | Low to medium. Check order, selected row, external edits, action guards, lock/expiry badges and first navigation. Avoid shifting a comparable delay onto the first page visit. |
| 2 | If the initial IPC wait dominates, measure each read. Consider a fresh, lean initial read projection or stop repeated reads on navigation where equivalent data is already required for the same transition. If the health predicate dominates, evaluate a cheaper equivalent computation against the existing rules compilation. | Potentially meaningful with large active lists or lock contention. Little gain if first rasterization dominates. | Medium for a read projection; medium to high for predicate equivalence. | Medium to high. Compare the same blocking-health results, warning visibility, lock freshness, time/allowance boundaries, IPC authentication and strict child exit. Preserve official extension wire bytes, rule versions and enforcement. |
| 3 | If UI-thread samples implicate row rebuilding or repeated visual invalidation, reduce only the measured work, such as a redundant publication on navigation or a high-cost search pass. Keep existing partial repaint and buffer reuse. | Interaction latency and resize or scroll frame consistency. Little expected idle-memory gain. | Medium | Medium. Test large selected lists, Unicode search, ordering, keyboard and scroll position. Verify DPI, painted output, accessibility and the corrected challenge field, including focus and paste restrictions. |
| 4 | If child private commit is large or grows on repeated navigation, isolate the retaining view, model or resource. Release only app-owned state whose lifetime has ended. Treat font fallback, image caches and the DIB as attributable costs before changing anything. | Unknown. Can improve a long open session if growth is confirmed. | Medium to high | High for typography or renderer-adjacent changes. Verify clear text, fallback and accessibility, normal close and no hidden child. Current evidence supports keeping the renderer and lifecycle. |

## Stage 5B startup timing

### Existing diagnostic coverage

The scheduled regression already logs launch, authenticated readiness, the Websites HWND, normal close, IPC completion and child exit to its protected diagnostic files. That fixture uses an in-memory database and can request close as soon as the HWND is visible. The existing logs are useful for lifecycle validation, and a Windows trace can correlate process creation, CPU and faults. Neither separates the normal tray launch's synchronous backend reads and model work or establishes first presentation and usable input. [Existing scheduled fixture](../crates/focuser-ui/src/platform/slint_process.rs#L630)

### Opt-in markers

An instrumented build emits `FocuserStartup` debugger messages only when `FOCUSER_SLINT_STARTUP_TIMING=1` is present in the launching processes' environment. Messages contain the Windows performance counter in microseconds (`qpc_us`), process IDs and a fixed phase name. Both processes use the same machine clock within a boot. Use `child_pid` on `child_spawn_returned` to join the opener to the child. Compare nearby markers in timestamp order. Some owner and child work overlaps.

| Measurement | Marker or interval |
|---|---|
| Tray request and worker scheduling | `open_request` → `owner_worker_started` for a fresh launch. `open_queued_existing_child` is the already-running path. `open_queue_full` records a dropped request. |
| Pipe creation and verified child launch | `owner_pipe_create_started` → `child_spawn_started` → `child_spawn_returned`. The launch interval includes desktop identity, job setup, process creation, suspended-child verification and resume. Use an OS process-start event if the Windows API creation time needs its own boundary. `child_mode_entered` is after executable startup and main-entry checks. |
| Slint initialization and authentication | `slint_initialize_started` → `slint_backend_selected` → `slint_event_loop_entered`. Compare the child's `child_pipe_open_started`, `child_pipe_opened` and `child_authenticated_owner` with `owner_pipe_connected`, `owner_authenticated_child` and `owner_received_child_ready`. The first open is sent by the owner, decoded by the child broker, and handled by the UI thread. |
| Window and model setup | `websites_component_create_started` → `websites_component_created` measures component construction. `model_bind_started` → `model_bind_completed` measures callback/catalog/model binding. `model_publish_started` → `initial_models_completed` measures final model publication. The gap after the snapshot reply also includes applying selection and list metadata. |
| Synchronous startup reads | Each of `list_snapshot`, `pomodoro_status` and `blocking_health` has a `_read_started` / `_read_returned` pair. Each interval includes the UI-thread wait, IPC, backend work and decoding. `initial_snapshot_failed` identifies a startup with an incomplete data load. |
| Visibility, drawing and usable input | `window_show_started` / `window_show_returned` and `initial_ui_state_published` mark show and setup, including sizing and focus. `first_redraw_dispatched` / `event_loop_after_first_redraw` bracket the first Winit redraw event and next queued turn. Slint 1.19.1's software renderer has no supported rendering notifier. This is a draw-attempt proxy. Use the visible frame from a video or a supported Windows presentation trace to confirm presentation. After seeing the populated page, type one character in **Search rules**. `first_filter_edit_started` / `first_filter_edit_handled` measures the first actual search update. Wait to type until the page appears and record the visible response separately. |

### Capture and interpret

1. On a Windows machine using the instrumented build through its normal startup path, run the following in ordinary Windows PowerShell, then sign out and sign back in. The elevated owner and the child both need to see the variable. A process-local change in a later PowerShell window is insufficient. Keep Defender enabled and use the existing startup task.

   ```powershell
   [Environment]::SetEnvironmentVariable('FOCUSER_SLINT_STARTUP_TIMING', '1', 'User')
   ```
2. Start Microsoft Sysinternals DebugView before opening Websites. Capture Win32 messages from both processes in the desktop session and filter to `FocuserStartup`. Use the current user session and elevate DebugView if needed to observe the elevated owner. Save only the filtered records. Use the cold/warm procedure above, with one search keystroke per opening. A filtered DebugView capture helps correlate the app phases with the external timings. Debugger collection can perturb timings, so retain a separate run with diagnostics disabled for comparison. [Microsoft DebugView](https://learn.microsoft.com/en-us/sysinternals/downloads/debugview)
3. Clear the user variable with `[Environment]::SetEnvironmentVariable('FOCUSER_SLINT_STARTUP_TIMING', $null, 'User')` after collection, then sign out and sign back in. The installed Stage 4B binary predates these markers. No installer is part of this stage.

Compare the largest **non-overlapping** intervals over repeated fresh-process opens. A launch or first-draw gap calls for Windows page-fault, CPU and rendering evidence. A dominant synchronous read calls for separating resident dispatch and lock wait from IPC and reply decoding, then testing its cost on representative lists. A dominant model span supports investigating the view-specific publication in rank 1. The two VMMap captures and approximate end-to-end timings support prioritizing latency but supply no phase-level winner. Select a change only after instrumented Windows observations.

## Stage 5B live timing and Stage 5C follow-up

The installed personal build at `4331c6604f2f8e952139809ff701e8409203570e` produced the following Windows QPC intervals. Times are milliseconds. The last row ends at a queued turn after a redraw event.

| Phase | Cold | Warm 1 | Warm 2 |
|---|---:|---:|---:|
| Request to child mode entered | 99.977 | 67.198 | 62.985 |
| Slint initialization to backend selected | 461.219 | 605.414 | 464.851 |
| Websites component creation | 3.695 | 2.065 | 2.250 |
| ListSnapshot read | 0.992 | 0.919 | 0.776 |
| PomodoroStatus read | 0.513 | 0.606 | 0.467 |
| GetBlockingHealth read | 0.851 | 1.202 | 0.783 |
| Initial UI publication to first redraw dispatch | 123.942 | 124.168 | 125.079 |
| Request to queued turn after first redraw | 710.351 | 821.846 | 675.401 |

Mean request-to-queued-turn time was **735.866 ms**. Backend selection averaged **510.495 ms** (69.4%), and publication-to-redraw averaged **124.396 ms**. The three synchronous reads together averaged **2.370 ms**. The user also separately estimated about 2 s cold and 1 s warm, compared with their earlier rough 5 s and 1.5 s observations. Neither those visual observations nor these three samples establish a controlled improvement. The original first-search marker was absent, so the samples do not establish first usable input or presentation time.

- **Backend selection.** Focuser explicitly selects Winit and software rendering. Slint 1.19.1 starts the `slint-font-collection` worker, builds Winit's event loop, then installs `SlintContext`, which joins the worker and completes font configuration. Fontique 0.12.0 loads the Windows DirectWrite shared factory and system font collection, enumerates family names and aliases, and configures fallback. Winit 0.30.13 sets DPI awareness, creates the helper HWND, and registers raw input. The Windows clipboard constructor returns a handle abstraction without opening the clipboard. Software surfaces and the GDI pixel buffer are initialized later, when a window is created or drawn. No fallback renderer trial or GPU initialization is apparent inside the measured interval. The source identifies font discovery and Winit setup as candidates. The samples cannot distinguish their costs or attribute DLL loads or page faults to either. Keep system fonts, accessibility and the renderer. If initialization remains dominant, capture a short Windows CPU, image-load and hard-fault trace and compare the `slint-font-collection` thread with the child main thread during the measured interval. [Slint selector](https://docs.rs/crate/i-slint-backend-selector/1.19.1/source/api.rs) · [Slint font prefetch](https://docs.rs/crate/i-slint-core/1.19.1/source/font_collection.rs) · [Fontique DirectWrite backend](https://docs.rs/crate/fontique/0.12.0/source/src/backend/dwrite.rs)
- **First redraw.** Winit's Slint adapter may draw before showing the window. On Windows the unmapped draw can be discarded. The adapter dirties the region after show but only explicitly requests a redraw if it lacks a presentable frame, so this path can depend on Windows queuing paint after sizing, backdrop and activation. No 124 ms timer was found in the traced path. The old publication marker also called `OutputDebugStringA` synchronously after sampling QPC, so debugger transport could be counted in the gap. Stage 5C requests one redraw after final visible setup using Slint's coalescing API. It skips the initial z-order raise only when the new Websites window is already foreground. Other opens and the foreground fallback still use their existing path. Stage 5C samples the publication and first post-publication redraw before emitting those markers, and samples both selector boundaries before emitting that pair. The compare must account for the measurement change. [Winit redraw and window visibility](https://docs.rs/crate/i-slint-backend-winit/1.19.1/source/winitwindowadapter.rs)
- **First search input.** The old marker only fired when an edit changed the normalized query. It also required the actual Search rules field to receive an edit. The missing marker does not identify focus, callback delivery, or input as the cause. Stage 5C marks the first non-synthetic, non-repeat window key press and separately records entry and completion of the first search-edit callback, even if normalization leaves the query unchanged. It records no key or query text. For the next capture, click directly in **Search rules** and type a letter. A window key marker without search markers narrows the investigation to focus or edit delivery. Both markers remain independent of visual presentation.

Backend internals, IPC, database reads and data/model behavior are outside the optimization diff. Validate startup gains with comparable repeated Windows openings at the same DPI, rules, and diagnostic settings. Record visible presentation and input responsiveness separately. Disabled markers skip QPC and debugger calls after a small gate. The capture does not justify a persistent UI process, resident preloading, or a renderer change.

## Stage 5D live comparison and closeout

The operator measured one first opening and two warm openings on personal Windows x64 using the attested Stage 5C build at `7a02ebf636830e1365aaf00f288adce54f5177a5`. Values are milliseconds.

| Phase | First | Warm 1 | Warm 2 | Stage 5D mean | Stage 5B mean |
|---|---:|---:|---:|---:|---:|
| Request to event loop after first redraw | 454.080 | 378.347 | 382.382 | 404.936 | 735.866 |
| Backend initialization | 268.130 | 255.663 | 254.329 | 259.374 | 510.495 |
| UI publication to first redraw dispatch | 118.936 | 70.594 | 74.116 | 87.882 | 124.396 |
| Key press to filter edit handled | 0.747 | 0.846 | 0.809 | 0.801 | Unavailable |

The observed startup mean was **330.930 ms lower (45.0%)**. All revised input markers were captured. The redraw endpoint is an event-loop proxy for startup. The input interval measures handling after a recorded key press. Actual presentation and time to first usable input were not directly measured.

This is a historical comparison across builds and sessions. Stage 5C revised timestamp collection to move debugger output outside the measured selector and redraw intervals. Workload and cache state were uncontrolled, and each session has only three openings. Backend initialization code was unchanged, so the full change in that interval cannot be attributed to Stage 5C. The observed differences do not establish a controlled speedup.

**Stage 5D and the performance optimization phase are closed.** The resource snapshots and six passed personal installation checks are recorded in the validation notes. The distribution hold remains in effect. [Stage 5D validation](native-win32-validation.md#stage-5d-personal-validation-and-resource-benchmark)
