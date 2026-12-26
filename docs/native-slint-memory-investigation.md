# Native Slint memory investigation

Reviewed `native-win32-watchdog` at `47212c1a01e89a9eccde716d79f8af194b20f4cf` and the actual packaged source `fdda47de4d8eede96d3646ba275e3d8faad44939`. The branch tip adds packaging approval and validation documentation. The [benchmark record](native-win32-validation.md#consolidated-slint-memory-benchmark) contains the user's measurements. This review used source and static inspection of the hash-verified installer payload. It did not execute the installer or profile Windows.

## Resident backend

The working set grew by **12.29 MB** during the browsing interval, with **0.04 MB** additional reported private memory. The best-supported explanation is that enforcement touched more pages and Windows kept more of them resident. That can include shared or shareable DLL and executable pages, mapped files if present, and formerly nonresident pages of already committed private memory. The reported private counter is unspecified. Even if it is Private Bytes, subtracting it from working set cannot quantify shared memory. Per-page attribution and allocation lifetimes remain unmeasured.

- **File-backed candidates.** The resident and child run the same PE image. Static inspection of `focuser-ui.exe` from artifact `17904556047`, checked against the build evidence, found around 22.0 MiB of `.text` and 10.5 MiB of `.rdata`. Direct imports include Winsock, GDI, User32, COM, DWM, DirectWrite, UI Automation and VC/UCRT. These are section sizes and imports, not the number of pages touched or resident. Clean image pages can be shared across the two processes and need not be counted twice as physical memory. SQLite reads can warm the OS file cache and SQLite's own pager buffers without SQLite database pages appearing as file mappings in the process. [Child dispatch](../crates/focuser-ui/src/main.rs#L88)
- **Browser traffic.** The loopback HTTP listener creates an OS thread per accepted connection and closes the connection after the reply. Each request allocates a buffered reader, parser strings and, when present, a body buffer and owned text. The response formatter copies headers and the response body into a new string, including a copy of the cached rules body on a full `200`. A `304` already omits that body. Threads, stacks, transient allocations and networking code can become hot during browsing. The repository extension client schedules two-second active polls, but traffic rate and request mix from the installed store versions were not captured. Measure the separate native-messaging host by PID if it appears. Its memory is outside this resident sample. [HTTP listener and wire formatting](../crates/focuser-ui/src/api.rs#L320) · [Native host](../crates/focuser-native/src/main.rs)
- **Enforcement, SQLite and history.** The resident shares a SQLite connection between engine operations. Active polling still evaluates schedules, locks, live grants and budgets before reusing one serialized rules response. Block reports can update daily counters, insert a history event and read the current count. Allowance ticks can query and update usage. The blocker takes a process snapshot on demand within a heavy tick, and the foreground watcher gates samples on activity. These are plausible sources of page faults and allocation churn. Dashboard and Statistics fetch through the UI when visible, so browsing with the UI closed does not populate their view models. The configured database size, query rates and SQLite pager high-water marks are unknown. [Rule freshness](../crates/focuser-core/src/engine.rs#L243) · [Statistics writes](../crates/focuser-core/src/db/mod.rs#L324) · [Blocker](../crates/focuser-ui/src/blocker.rs#L33) · [Foreground watcher](../crates/focuser-ui/src/foreground_watcher.rs#L22)
- **Retained state.** Block-list data uses a shared snapshot, with local invalidation and SQLite `data_version` for external writes. Keep it and the single `/api/rules` response cache. Browser heartbeat state is limited to recognized browser types and 16 profiles per browser. Recent override hosts cap at eight. Block-report deduplication prunes by age on writes, though the map can retain capacity after a burst. Allowance and Pomodoro event vectors are concrete retention candidates. The native tray has no periodic drain for those queues in the reviewed tree. Confirm that the intended consumer or retention lifetime can be preserved before changing them. Their growth depends on allowance thresholds and phase events, and the browsing results do not implicate them. [Snapshot](../crates/focuser-core/src/db/mod.rs#L200) · [Heartbeat and deduplication](../crates/focuser-ui/src/api.rs#L76) · [Allowance tracker](../crates/focuser-core/src/allowance.rs#L27) · [Pomodoro event queue](../crates/focuser-app/src/context.rs#L272)

## Slint window

The child accounted for **63.97 MB working set and 19.72 MB reported private memory** with Websites open. The test observed the child exiting, so its renderer, models, fonts and process-local caches do not constitute a persistent resident allocation after close.

- Slint 1.19.1 uses Winit with the software renderer and accessibility. The exact build's native dependency report and PE imports show no Tauri/WebView2 or alternative GPU renderer. Windows composition and font/accessibility libraries still contribute code and resources. In the locked backend, Softbuffer creates a 32-bit GDI DIB sized to the physical client area. One 1220×800 surface costs about **3.7 MiB at 100% scale** or **8.4 MiB at 150%** if the window reaches its preferred logical size. These are estimates for one pixel buffer. Actual dimensions, additional surfaces and compositor costs were not measured. [Features](../crates/focuser-ui/Cargo.toml#L71) · [Backend selection](../crates/focuser-ui/src/platform/slint_process.rs#L308) · [Window size](../crates/focuser-ui/native-ui/websites.slint#L259)
- The embedded Inter Variable file is about 860 KiB on disk. Font registration, system fallback, text shaping, layout and glyph caching add workload-dependent costs beyond that file size. Slint's image cache has a 5 MiB weight budget in the locked dependency, which is neither preallocated RAM nor a bound on every rendered image allocation. The app logo is 128×128, about 64 KiB for a single decoded RGBA buffer, and icons are mostly SVG. The presence and file sizes of the assets give no reason to attribute tens of MB to them. Use live module and allocation evidence to separate DirectWrite, font mappings, glyphs, rendering buffers and application models. [Embedded resources](../crates/focuser-ui/build.rs#L10) · [UI assets and font](../crates/focuser-ui/native-ui/websites.slint)
- Stage 3A–3C already limits rule data to the selected list, reuses models and changed rows, and deduplicates visible Dashboard/Statistics refreshes. Schedule, Settings and Dashboard are conditionally instantiated, and allowances and schedule refreshes are visibility-gated. Websites setup still constructs starter models and publishes two presentation orders of list rows before the user opens Block Lists. Measure those costs with large configurations before deferring presentation work. Selected rules and blocking-health data are needed at first paint. [Model binding and row publication](../crates/focuser-ui/src/platform/slint_pages.rs) · [Page conditions](../crates/focuser-ui/native-ui/websites.slint#L640)

## Ranked opportunities

These are the original investigation's candidates, ranked before the Stage 4A and 4B results. Benefits are estimates in kind. No MB savings have been measured. The HTTP allocation work is complete, and other resident optimization is deferred pending new evidence. [Stage 4B live results](native-win32-validation.md#stage-4b-live-benchmark)

| Rank | Candidate | Expected benefit | Risk / complexity | Regression evidence if approved |
|---:|---|---|---|---|
| 1 | Reduce temporary allocations per HTTP request. Parse method/path without a vector and compare header names without lowercasing an entire line. Avoid the extra large `200` body copy only if measured and write handling stays correct. | Small typical; potentially larger on large rules responses or concurrent profiles. Primarily less churn. | Low / low for parsing; low–medium / low for response writes | Existing raw HTTP ETag/304 and rules freshness tests. Compare full response bytes, mixed-case headers, partial writes, CORS, redirects, old clients without validators and concurrent polls. Verify ordinary blocking and Intentional Override separately in both official extensions. |
| 2 | Profile request-thread count, stack commitment and latency. Change connection scheduling only if peaks materially explain private memory or CPU. | Potentially meaningful transient savings with several simultaneous connections. Little expected for quiet steady state. | Medium–high / medium | Multi-profile bursts and slow-peer isolation alongside status, allowance ticks, heartbeat and override requests. Preserve deadlines and prevent one client from starving enforcement. |
| 3 | If SQL dominates, reduce duplicate DB work or temporary projection allocations while keeping evaluation fresh. Measure pager use before changing SQLite settings. | Small for ordinary configurations; potentially meaningful with frequent ticks or many protected lists. | Medium–high / medium | Schedule/grant expiry, daily/shared allowance transitions, protected mutations, direct CLI writes, database error behavior and recorded history/count equivalence. |
| 4 | Measure native allowance and Pomodoro queue high-water marks over long sessions. Define delivery and retention with the intended consumer if growth is confirmed. | Small for ten-minute browsing; potentially useful for long-running residents. | Medium / low–medium | Threshold, day rollover, phase/tamper and reopen behavior. Preserve notification delivery, ordering where required, and quota enforcement. |
| 5 | Defer view-specific UI models until the relevant page is first needed if allocation traces justify it. | Small for normal lists; potentially meaningful first-open savings for large lists. Open-window only. | Low–medium / medium | Model identity, selection/focus restoration, external edits, lock badges, unchanged chart scopes, and the exact scheduled close and child-exit regression. |

The software surface, font fallback, accessibility, enforcement state, and authenticated unelevated child all serve current behavior. Keep them. The evidence does not justify changing the renderer or installer, consolidating privilege boundaries, removing dependencies based on their names, or tuning the working-set counter.

## Stage 4A — two resident VMMap snapshots

Use the installed consolidated Slint build on your personal Windows PC. Keep Defender and real-time protection enabled and leave the official Chrome and Firefox extensions, profiles, and Focuser rules as they are. Keep Websites and other Focuser windows closed throughout. Use one browser for this first pair and note whether it is Chrome or Firefox. [Official Microsoft VMMap download](https://download.sysinternals.com/files/VMMap.zip) · [Sysinternals instructions](https://learn.microsoft.com/en-us/sysinternals/downloads/vmmap)

1. Extract VMMap and open `vmmap64.exe` as administrator so it can inspect the elevated resident. In PowerShell, find the PID that owns Focuser's loopback listener.

   ```powershell
   Get-NetTCPConnection -State Listen -LocalAddress 127.0.0.1 -LocalPort 17549 |
       Select-Object -ExpandProperty OwningProcess -Unique |
       ForEach-Object { Get-Process -Id $_ } |
       Select-Object Id, ProcessName, Path
   ```

   Select that PID in VMMap. It should be `focuser-ui.exe` under `C:\Program Files\Focuser Machine` on a standard installation. The unelevated Slint child can have the same executable name, but it does not own the listener. If the command does not identify the installed resident, stop the capture and report what it returned.

2. **Settled background.** Leave the chosen browser open and idle for about two minutes. In VMMap, press **F5** to refresh. Take a screenshot of the upper summary table, or save a native snapshot as `resident-idle.mmp`.
3. **After active enforcement.** Browse normally for about ten minutes in the same browser. Confirm one site already blocked by your rules is blocked and a known allowed site opens. Keep the browser open and leave the Focuser UI closed. Immediately refresh VMMap with **F5** for the **same PID** and capture `resident-browsing.mmp` or a second screenshot. If the resident restarted, take a fresh pair with the new PID. Share the two captures and note the PID, browser, approximate duration, and blocked/allowed outcome.

Capture these columns for **Total, Image, Mapped File, Heap, Stack, and Private Data** in both snapshots. Widen VMMap so all columns are visible and keep its displayed units.

| VMMap column | Meaning |
|---|---|
| **Total WS** | Physical memory currently resident for that row. |
| **Private WS** | Resident pages private to this process. |
| **Shareable WS** | Resident pages eligible for sharing. **Shared WS**, if shown, is the subset currently shared. |
| **Committed** | Committed virtual memory for the row, including pages currently outside the working set. Record **Private** as well for the private portion of commit. |

**Image** identifies executable and DLL mappings. **Mapped File** identifies non-image file mappings. **Heap** covers allocator heaps, **Stack** covers thread stacks, and **Private Data** captures other private allocations outside those categories. Compare each row and column separately. An increase concentrated in Image or Mapped File shareable working set with flat private commit supports page warming. An increase in Heap, Stack, or Private Data commit points to where to investigate next. Two snapshots can locate growth without establishing a leak.

## Stage 4A result

[Full VMMap measurements](native-win32-validation.md#stage-4a-vmmap-result) are recorded for resident PID `5708`, before and after browsing. Total working set fell from 24,840 to 23,668 KiB. At the final sample, 20,964 KiB (about 89%) was shareable and 21,164 KiB was Image working set. These are overlapping classifications. Private bytes rose from 4,796 to 5,560 KiB. Private heap commit rose 760 KiB and stack commit held at 212 KiB. This identifies heap commit as the main private change. It does not attribute it to a particular allocator call or indicate leaked live objects.

Stage 4B therefore measures HTTP-path allocation requests and bytes as an independent churn target. It does not treat a lower synthetic allocation count as proof of lower resident working set.

## Stage 5A UI profiling

Stage 5A focuses on the unelevated UI child's startup, memory and responsiveness. The [startup analysis and Windows capture procedure](native-slint-startup-profiling.md) distinguishes first open, warm reopen and activating an existing window, and provides the ranked UI follow-ups.

## Stage 4B HTTP allocation benchmark

Baseline `e1e9df719be808d8a2ee4d696e40ec98a9b59b1a` isolates the existing HTTP framing and measures it before the optimization. Candidate `a70db73b44c26f6187077beba9919d4aa0a01483` uses the same fixture, inputs, Rust 1.100.1 and optimized test build. The harness warms up once and measures 1,000 operations per case. Counts include allocation, zeroed allocation, and reallocation requests. Bytes sum the requested sizes, including the full requested size of reallocations. They are neither live bytes nor peak memory. The parser includes the existing 8 KiB buffered read. The response fixture starts with a prebuilt body and preformatted route-specific headers. Socket, thread, database and rules-generation work are outside this measurement.

| Case | Calls before → after | Bytes before → after |
|---|---:|---:|
| Parse rules polling GET | 11 → 6 | 8,454 → 8,298 |
| Parse mixed-case JSON show POST | 14 → 7 | 8,519 → 8,318 |
| Write rules 200, small body | 2 → 2 | 416 → 416 |
| Write rules 200, 60,036-byte body | 3 → 2 | 60,710 → 416 |
| Write rules 304 | 1 → 1 | 316 → 316 |

The request parser reads method/path without a vector, avoids lowercased copies of ASCII header lines, and reuses the input buffer for valid UTF-8 bodies. The large rules case saves **60,294 requested allocation bytes per response**. The HTTP writer sends the headers and the existing response body as separate slices in one vectored TCP write when accepted together. It handles short and interrupted writes. Existing routing, response bytes, and enforcement decisions are preserved.

The table matched on Linux x64 and Windows x64 MSVC. The Windows run passed three wire tests including the allocation benchmark, all 37 loopback API tests, and the Slint-child IPC continuity regression. The focused tests cover header matching, lossy decoding, exact 200/304/302/204 responses and partial writes across the header/body boundary. The later consolidated Stage 4B build passed personal live checks with both official browser extensions. [Allocation harness and regression tests](../crates/focuser-ui/tests/http_wire.rs) · [Windows CI](https://github.com/Enderitos/Focuser-edited/actions/runs/51938601363) · [Live results](native-win32-validation.md#consolidated-personal-candidate-and-challenge-follow-up)

From either revision, the harness can run without building the UI:

```powershell
rustc +1.100.1 --edition 2024 --test -O crates/focuser-ui/tests/http_wire.rs -o "$env:TEMP/focuser-http-wire.exe"
if ($LASTEXITCODE -eq 0) { & "$env:TEMP/focuser-http-wire.exe" --nocapture }
```
