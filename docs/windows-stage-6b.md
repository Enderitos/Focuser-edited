# Stage 6B resident and window recovery

The baseline is `970b127050cad3ec2611a16e95cdd01ac9d8813e`. The distribution hold applies. Stage 5E and Stage 6A live validations remain pending. [Stage 6A architecture and checklist](windows-stage-6a.md) · [Distribution hold](native-win32-validation.md#distribution-hold)

## Findings and changes

- The protected one-minute recovery task already verifies the task action, task ACL, interactive principal, session, and recorded image, PID and creation time. The resident owns port 17549 and verifies the account and process behind an existing listener. The checker previously discarded the departed identity before calling Task Scheduler. It now keeps that identity until replacement enrollment, with a monotonic one-minute minimum between attempts and a limit of three attempts per sign-in.
- The blocker, HTTP listener and foreground allowance watcher previously had no shared failure policy. An essential thread that returns, panics, or detects an unrecoverable engine lock failure now reports the fault and exits the resident through its existing application error path. The resident keeps its listener ownership until process exit and preserves any active hosts entries. Short accept failures get bounded retries. The protected task restores an enrolled resident from SQLite, including rules, schedules, consumed allowances, grants and locks.
- Tray Quit checks protection while recording the authorized exit and reports a failed recovery-state write. The established setup and uninstall authorization remains in effect. The watchdog waits while a verified upgrade coordinator is active. It can recover an abandoned handoff when the coordinator is gone and the two protected tasks still permit startup.
- A window child crash or channel failure releases the authenticated pipe, process handle and private job before the tray can reopen it. Open requests arriving during cleanup are coalesced. The replacement uses a fresh authenticated pipe. A normal window exit is classified by the child's exit status. A command timeout retires the channel without replaying the command.
- The browser starts and owns the native messaging host. The host's identity and framing and the extensions' loopback API remain compatible with the existing store builds. Recovery does not create a service or change the installed task permissions.

## Limits

Hosted tests drive simulated failures, native process and pipe fixtures, and disposable scheduler probes. Production recovery depends on an enrolled resident, enabled tasks, a working scheduler, and access to the protected installed executable and database. A live process that merely stops answering requests is reported as unresponsive. The checker leaves that process running. Existing hosts entries stay in place during recovery, and browser rules update when the official extensions check in. A recovered process anchors UTC at startup as described in Stage 6A.

## Live Windows checklist

Use the later consolidated build on isolated Windows with Defender enabled. Record the source SHA, task state, signed-in account and session, and PID of the port 17549 listener.

1. With a scheduled block, a native lock, a spent allowance and an IOV grant in effect, end the resident in Task Manager. Verify a single replacement in the same account and session, restored state and enforcement, and reconnection in unmodified official Chrome and Firefox.
2. End the unelevated Slint child. Open Websites several times in quick succession. Verify one new authenticated window, unchanged listener PID, and native lock enforcement. Close it normally and verify the child exits.
3. Verify that lock-protected Quit is refused and authorized Quit leaves the resident stopped through a recovery interval. Exercise the protected upgrade handoff, its interrupted setup case, and uninstall. Check that task suspension, restoration, and retirement follow the documented maintenance path.
4. Run the strict scheduled Slint launch test under an unelevated interactive Explorer shell and record the result. Complete the Stage 5E unlock and Stage 6A power and time checks in the same consolidated build.
