# Stage 7B visual design and motion

Base `a6ee49d` on `codex/stage-7a-layout-functional-ux`. Work is on `codex/stage-7b-visual-design-motion`.

## Implementation

- Windows `UISettings` supplies the accent and change notification. Documented DWM colorization is the alternate source, with blue as the final fallback. The Win32 window also handles appearance broadcasts and reads the Windows animation preference. Opaque primary fills choose a black or white foreground by contrast. Accent text, focus rings, selected surfaces and borders use separate derived shades. Warning, success and error colors stay semantic.
- Shared typography, focus rings, icon sizes and button states carry across the existing layouts. The Slint command holds use destructive styling. The sidebar, segmented controls, app-owned answer context menu and dialog surfaces share translucent gradients and borders. Standard Slint widgets retain their built-in editing and dropdown behavior.
- The sidebar and segmented groups slide one pill at a time over 240 ms. Their geometry follows the current layout and page activation happens immediately. The toggle thumb stretches as a function of its position during its 210 ms transition, so a reversal starts from the current value.
- A successful enable through the block list UI starts one 1.25-second burst of 24 muted particles. The overlay accepts no input. Reduced motion snaps indicators and suppresses the burst. Closing the main window cancels it, and the conditional particle subtree is dropped when the burst ends.

## Files and runtime cost

- `native-ui/theme.slint` contains the palette, controls and effects. `websites.slint`, `dashboard.slint`, `schedule.slint`, `settings.slint`, `allowances.slint`, `challenge-entry.slint`, `mindful.slint`, `modal.slint`, `override-settings.slint` and `protection.slint` apply the shared styles.
- `slint_appearance.rs` reads preferences and owns the window-scoped native subscription. `slint_websites.rs` attaches and releases window resources. `slint_pages.rs` triggers the celebration after command success. `slint_visual_tests.rs` exercises the effects with an offscreen clock.
- All new work belongs to the temporary Slint process. Accent changes are event driven. Declarative animations settle after property changes. The burst timer runs only during a celebration. The existing software renderer, page loading and model ownership remain in place. The visual changes add no install, protocol, database or resident enforcement work.

## Verification

- `.github/workflows/windows-stage-7b.yml` runs the Windows Slint and classic native checks.
- Live checks still include Windows Settings accent and animation changes while both windows are open, keyboard and pointer use in the answer menu, narrow layouts and DPI, and visual contrast on light and dark accents. Stage 7A live checks and Stage 8 reliability checks retain their prior status.
