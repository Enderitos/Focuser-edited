# Focuser development instructions

## Priorities

- Make native Windows Focuser usable every day. Prioritize website blocking, reliable startup and installation, lock protections, and the official browser extensions. Preserve schedules, allowances, Intentional Override, application blocking, and Focus/Pomodoro. Get approval before removing optional features.
- Keep changes focused and output concise. Read additional documentation only when relevant. Defer non-blocking issues until normal daily use. Keep gitignored `internal-docs/` private and out of commits.

## Architecture and data

- Keep one resident Rust desktop process with a Win32 tray and on-demand Slint software-rendered windows. Release window resources on close and keep idle RAM and CPU low. Keep Tauri as a parity reference and preserve the classic native fallback during migration. The native app must run without an embedded browser or a separate enforcement daemon.
- Reuse the Rust engine, hosts-file enforcement, SQLite database, loopback API, and separate native messaging host. Route GUI, CLI, and devserver actions through `focuser-app` commands. Preserve the CLI's direct database access.
- Preserve stored data and enforcement behavior across upgrades. Keep migrations in `focuser-core/src/db/migrations/`. Use Serde at data boundaries, UUID v4 entity IDs, and Chrono with UTC storage and local display. Keep generated TypeScript types in sync with Rust.
- Keep Slint components, UI models, and shared logic portable for future Linux support. Isolate OS APIs in platform modules or existing per-OS implementations and keep callers platform-independent. Add abstractions only when needed.
- Profile scan or foreground-tracking changes when relevant. Suspend work only when active rules, allowances, warnings, and protection checks can still run correctly.

## Official browser compatibility

- Support the unmodified Chrome Web Store and Firefox Add-ons extensions. Preserve extension IDs, manifests, installation simplicity, the loopback API on port 17549, and the separate native messaging contract. Use the desktop and existing protocols first. Users must never need a custom extension, developer mode, sideloading, or a store update for compatibility.
- Stop and report threats to either official extension. Investigate desktop-side alternatives and get explicit approval before any unavoidable extension change. Verify ordinary blocking and changed feature behavior separately. Distinguish automated evidence from live tests and name the browsers and platforms actually tested.

## Windows security

- Preserve the protected machine installer and startup task, elevation checks, single-instance behavior, and maintenance commands. Use standard APIs, least privilege, and conventional installers. Get approval for changes to installer or application privileges.
- Keep Defender enabled. Never bypass security controls, add exclusions, manually allow detections, restore quarantined installers, or evade scanning. Hold flagged binaries and block release while detections remain unresolved. Execute security tests only in isolated Windows environments with Defender enabled. Distinguish static comparisons from execution.
- Pin test build inputs, verify external tools and lockfiles, and record the source SHA and installer SHA-256 when packaging. Retain provenance attestations where supported.

## Validation and implementation

- During development, run only feature-relevant checks and applicable mandatory safety checks. Reuse evidence when the tested code, inputs, and environment still apply. Documentation-only edits require a diff review. Fix relevant failures before publishing and report what remains unverified.
- Reserve comprehensive suites and CI matrices for releases and significant architectural changes. Validate Windows changes on Windows. For relevant extension changes, typecheck and test the shared WXT extension and build both browser packages when validating package compatibility. Avoid unrelated CI runs, exhaustive edge-case testing, repeated benchmarks, and unnecessary log review.
- Follow Rust 2024 and existing conventions. Use `thiserror` for library errors, `anyhow` in binaries, Tokio for async work, and structured `tracing` at relevant entry points. Propagate library errors. Justify dependencies and document any necessary unsafe code. Hash passwords with Argon2.
- Keep unit tests near the code and integration tests in crate `tests/` directories. Use temporary directories for filesystem tests and in-memory SQLite where practical.

## Mandatory visual approval for UI work

- Before implementing a significant redesign, present the proposed layout or an interactive mockup and obtain explicit design approval. Obtain new approval for material deviations from an approved design.
- After any user-visible change, use the existing GitHub Actions preview workflow to render the exact candidate commit in the native Slint app or an appropriate native Windows fixture. Upload PNGs covering affected pages, dialogs and interaction states at normal and constrained sizes, with long text, relevant DPI scales and light/dark appearance where applicable. Capture diagnostic frames before visual assertions when possible, and preserve available frames on failure.
- For animation changes, add frame sequences, recordings or automated motion assertions. Static screenshots alone do not validate motion. Distinguish conceptual mockups, native renders and live runtime evidence, and report visual defects and limitations honestly.
- Report the candidate SHA, workflow link, PNG artifact name and a concise change summary. Wait for explicit user visual approval before packaging, publishing or releasing. Passing compilation, CI or regression tests does not grant visual approval. Fix visual defects and produce fresh previews before requesting approval again.
- Use the preview workflow for screenshots without building an installer. Do not poll GitHub Actions unless the user explicitly asks. Prefer manual workflow checks and reuse packaging-only workflows. This gate adds to the existing security, official extension compatibility and release approvals.

## CI and quota efficiency

- After pushing a commit that triggers GitHub Actions, report the commit SHA and workflow link, then end the turn immediately.
- Never wait for, monitor, or repeatedly poll GitHub Actions.
- Do not use sleep loops, `gh run watch`, or repeated workflow status queries.
- The user will check CI manually and provide the results.
- Investigate workflow failures only when explicitly requested.
- Do not dispatch duplicate workflows.
- Exceptions require explicit user authorization for the current task only.
