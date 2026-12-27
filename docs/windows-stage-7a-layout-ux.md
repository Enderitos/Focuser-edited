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

- Local Slint compilation: `cargo check --offline --manifest-path /workspace/.focuser-slint-snapshot/Cargo.toml`.
- Local offscreen hold interaction test: pointer and keyboard completion, early release, departure, focus loss, and single execution.
- Windows CI: `.github/workflows/windows-stage-7a.yml` runs Slint and classic native tests without packaging or installing binaries. Record the run links and results after the branch push.
- The hosted Windows checks cannot replace live interactive tests for keyboard focus, window switching, narrow layouts or screen readers. Stage 8 retains the deferred sleep/hibernate/clock, crash recovery, and battery startup tests.

## Scope

This stage changes the Slint interface. The classic Win32 fallback remains available for parity and is regression checked, but its older controls do not use the Slint hold control. Stage 7B theme and animation work is deferred. No installer or release is produced.
