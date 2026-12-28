# Stage 7A: layout and functional UX

Base: Stage 6E personal packaging revision `83c1e321c568e302112bdcc9369431c27564bae9`.
Branch: `codex/stage-7a-layout-functional-ux`.

## Behavior

- The on-demand Slint window starts on Dashboard when no valid last page exists. Main navigation saves the selected page in the interactive user's local Focuser data directory. A plain tray activation keeps the open page. Explicit in-window navigation selects its requested page. Website rules remain lazy when the restored page is Dashboard.
- Block list names open an inline editor when clicked or keyboard activated. Enter and Save submit through the existing `RenameBlockList` command; Escape and Cancel discard the draft. The command core retains empty-name validation, duplicate-name policy, and native lock enforcement.
- A shared Slint hold control requires 1.5 seconds of continuous pointer or Enter/Space input. It shows progress while held, disarms on release, departure or focus loss, and fires once until the input is released. It does no idle work.
- Sidebar icons use the common icon size. List card controls step aside while the inline editor is open so the editor fits narrower windows. The existing styles and page layout remain recognizable.

## Destructive-action inventory

| Slint action | Hold | Confirmation | Backend guard |
| --- | --- | --- | --- |
| Remove website rule or exception | Yes | No | Command core |
| Delete block list | Yes | No | Native list lock and command core |
| Delete daily allowance | Yes | No | Allowance protection and command core |
| Delete all data | Yes | No | Restore lock and command core |
| Delete usage history | Yes | No | Command core |
| Reset daily allowance usage | Yes | Yes | Allowance protection and command core |
| Reset preferences | Yes | Yes | Settings lock and command core |

Import catch-all confirmation and Mindful Unlock challenges are retained. Ordinary disabling, navigation, cancellation and unsaved schedule editing are outside the destructive-action policy.

## Validation

- Local checks passed for Slint compilation, the offscreen pointer and keyboard hold regression, and 105 shared command tests. The follow-up passed locked Cargo metadata, formatting for the changed Rust file, and Git whitespace checks.
- [Original Windows run](https://github.com/Enderitos/Focuser-edited/actions/runs/52161615353) at `e245925`: classic native passed. Slint stopped at compilation with E0433 because both navigation tests used `tempfile` without a direct test dependency. No Slint assertions ran.
- The follow-up uses the existing locked `tempfile` version as a Windows dev dependency and gives the window lifecycle test a private saved-page file initialized to Websites. This preserves the original rule refresh and window lifecycle assertions while keeping Dashboard as the production fallback.
- [Windows rerun](https://github.com/Enderitos/Focuser-edited/actions/runs/52221662082) at `d22a4dc` passed both jobs. The native Slint harness reported 157 passed, 6 ignored and 1 filtered out by the existing tray test exclusion. Shared command authorization passed all 106 Windows tests. Classic native passed its platform and installer guard tests.
- Live Windows checks still cover keyboard focus, window switching, resizing, screen readers and navigation across a Windows restart. Stage 8 retains sleep, hibernate, clock changes, crash recovery and battery startup.

## Changed files and runtime cost

- Slint layouts and interactions: `allowances.slint`, `dashboard.slint`, `modal.slint`, `schedule.slint`, `settings.slint`, `theme.slint` and `websites.slint`.
- Native UI and tests: `slint_pages.rs`, `slint_websites.rs` and `slint_navigation.rs`.
- Verification: `windows-stage-7a.yml`, `crates/focuser-ui/Cargo.toml` and `Cargo.lock`.
- Navigation reads a small local file on window creation and writes on main page changes. Hold timers run only during an active hold. The test dependency adds no runtime dependency.

## Scope

This stage changes the Slint interface. The classic Win32 fallback remains available for parity and is regression checked, but its older controls do not use the Slint hold control. Stage 7B theme and animation work is deferred. No installer or release is produced.
