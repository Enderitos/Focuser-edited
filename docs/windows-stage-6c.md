# Stage 6C official extension connection reliability

Stage 6C starts from `afe12d6d3d3bca82f1e32849fb97c3d3a142ed17`. The distribution hold applies. The consolidated build still needs the Stage 5E, 6A and 6B live checks. [Stage 5D store-extension evidence](native-win32-validation.md#stage-5d-personal-validation-and-resource-benchmark) · [Stage 6A power and time](windows-stage-6a.md) · [Stage 6B recovery](windows-stage-6b.md)

## Architecture and fixes

- The store extensions poll `127.0.0.1:17549` for rules and send profile heartbeats through the existing HTTP API. Chrome's service-worker alarm and the clients' ordinary polling handle reconnects. The resident still reevaluates current rules, schedules, allowances, locks and IOV grants before serving a cached 200 or 304 response. A replacement resident derives responses from its own current state.
- The listener previously counted incomplete HTTP headers and unrelated requests as browser check-ins. It now requires a complete bounded request and records a rules check-in after writing the response. The dedicated profile heartbeat still carries private-window access. Reads have a five-second request deadline, request headers and bodies have size limits, and the listener has a bounded number of active requests. Partial writes retain the Stage 4B vectored response path.
- The 120-second check-in window ages during Windows sleep. The configurable close grace uses awake time in the native resident. A browser restart gets a fresh process-specific grace when its new main PID is observed. Existing grace resumes after sleep, and one browser's check-in leaves the other browser's status independent. A final coverage check uses the same freshness rule as the normal scan. The blocker requires a readable main-process command line on platforms whose helpers share the browser's executable name.
- The machine-wide Native Messaging registration and four-byte length-prefixed JSON envelope are retained. The legacy host bounds IPC requests to two seconds and one MiB of reply data. Malformed JSON in a complete frame returns an error and leaves the next frame readable. Partial frames or invalid lengths close the session so a later browser connection can start cleanly.

## Limits

The official store builds use HTTP. The legacy host still expects the former JSON IPC service for rule and event forwarding, so its local Ping/Pong and framing tests are separate from tests of official extension traffic. The resident cannot wake an extension service worker. A browser reconnects on its next supported request, and the watchdog recovers a departed enrolled resident on a later eligible check. The current wire reports browser family and profile, with no binding to individual process IDs. Process-specific grace therefore uses the observed main PID, while coverage remains per browser family. A process whose role cannot be read waits for a later scan.

## Live Windows checklist

Use the later consolidated installer on isolated Windows with Defender enabled and the unmodified Chrome Web Store and Firefox Add-ons extensions. Record the source SHA, both browser and extension versions, the listener PID, and whether private-window access is enabled.

1. Open Chrome and Firefox together. Check connection, ordinary blocking, a live rule update, and lock enforcement in each. Restart one browser at a time and confirm the other stays connected. Test private-window access and the configured warning or closure separately.
2. With both browsers open, idle long enough for the Chrome service worker to suspend. Exercise sleep, hibernation and a network change. Check that healthy browsers stay open and refresh on resume. Cross a schedule boundary and let an IOV grant expire during a disconnect. Verify the refreshed rules and remaining allowance.
3. End the resident with the protected recovery task enabled. Confirm one replacement listener in the correct session and both browsers reconnect without reinstalling their extensions. Repeat through authorized Quit, a manual relaunch, and a protected upgrade to verify the expected recovery and maintenance behavior.
