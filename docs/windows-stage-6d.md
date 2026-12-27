# Windows Stage 6D scheduling, allowances and startup

Stage 6D builds on Stage 6C at `1c58a42cfb6669cac3850980c33d37c63653c7b5`. The distribution hold remains in effect.

## Findings and changes

- The browser projection flattened exceptions across lists unless a shared allowance was active. The same flattening leaked exceptions into each list when an Intentional Override (IOV) grant added scopes. The resident now emits the existing per-list scopes where needed. Each exception or grant applies only to its own list. Daily allowances still apply to eligible unscheduled rules. Scheduled keyword, URL and executable path/title rules now retain enforcement alongside daily allowances. The HTTP endpoint, native messaging identities and wire fields are unchanged.
- Recurring schedules use local civil time with inclusive starts and exclusive ends. The existing DST policy advances skipped boundaries to the first valid local time and spans both passes of a repeated interval. A gap swallowed by DST can join two weeks into one finite occurrence. Full scheduled protection unlocks now apply only when the current occurrence end matches the authorized end.
- The Windows resident bounds browser allowance reports by the uninterrupted awake time observed since start or resume. A report crossing midnight charges only its current-day portion. Existing database rows retain consumed budgets and grants. A protected watchdog restart in the same Windows logon and boot restores the previous elapsed UTC anchor, including time spent asleep, so changing the wall clock before a crash does not shift existing expiration deadlines.
- Windows startup already used a protected Program Files executable, a specific interactive account, highest run level, a single-instance policy and both battery restrictions disabled. Native startup now reads the task's enabled flag via Task Scheduler COM on any display language. Provisioning verifies the logon trigger, execution limit, single-instance policy and battery flags after registration. Task ACLs and recovery registration are unchanged.

## Validation limits

Rust fixtures model DST, time changes, hibernation and overlap. Hosted Windows runs exercise scheduler definitions and disposable task probes. An installed Windows session is required to prove protected scheduled launch, battery startup, and behavior with the official store extensions. A fresh boot or logon starts from Windows wall time. Weekly schedules and daily rollover follow the Windows timezone, and a browser resumes communication on its own existing retry or poll. Clients that only understand the legacy flat fields cannot enforce list-local precedence.

## Consolidated live Windows checklist

Use the same consolidated build for all checks on an isolated Windows installation with Defender enabled and unmodified Chrome and Firefox store extensions. Record the build SHA, Windows account and session, task history, and resident/API identity. Include AC and battery runs.

- **Stage 5E**. Exercise Mindful Unlock and protection challenges. Verify rejected answers, focus loss, cancellation, and successful authorized unlock against the persisted native lock.
- **Stage 6A**. Sleep and hibernate across schedule, allowance, and grant boundaries. Change the wall clock and timezone, then verify civil schedules, elapsed locks and grant deadlines, and resumed enforcement.
- **Stage 6B**. Terminate the resident and Slint child separately. Verify watchdog recovery to one elevated resident and one loopback listener on port 17549, then reopen Websites. Verify authorized exit, upgrade and uninstall do not cause an unintended restart.
- **Stage 6C**. Run both browsers concurrently. Restart each browser, allow extension background suspension, and interrupt the resident connection. Verify bounded grace, independent check-ins, and current blocking after reconnection without updating the extensions.
- **Stage 6D**. Verify sign-in and delayed sign-in on AC and battery, battery transition while running, and sign-in after an unclean shutdown. Confirm the protected executable, expected user and session, duplicate-instance protection, and absence of a visible PowerShell window. Cross overnight and independently overlapping schedule boundaries, including DST gap and repeated-hour cases in a test VM. Confirm remaining and exhausted allowances persist across crash, usage resumes without charging suspended time, and IOV expiration refreshes both browsers without opening any independently blocked page.
